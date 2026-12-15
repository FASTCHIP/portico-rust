use std::collections::{BTreeSet, HashSet};

use portico_model::{AccountMeta, ProfileDraft, ProfileMeta, Protocol, Settings};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, Result, vault::Credential};

pub(crate) const MAX_ROWS: usize = 25_000;
pub(crate) const EXPORT_FORMAT: &str = "portico-rust-sessions-v1";

fn nullable<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Credential>, D::Error> {
    Option::deserialize(d)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    // Local to this identity, not part of portable SessionFields.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Box<portico_model::GatewayRef>>,

    pub id: String,
    pub fields: SessionFields,
    #[serde(deserialize_with = "nullable")]
    pub password: Option<Credential>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    pub meta: AccountMeta,
    pub password: Credential,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Database {
    pub version: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_groups: Vec<portico_model::DynamicGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<(String, u64)>,
    pub profiles: Vec<Profile>,
    pub accounts: Vec<Account>,
    pub folders: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub folder_tags: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(deserialize_with = "read_settings")]
    pub settings: Settings,
}

// Old releases always wrote these inert keys. Keep the actual old mouse behaviour
// on migration; afterwards copy_on_select is an explicit, persistent preference.
fn read_settings<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Settings, D::Error> {
    let mut fields = serde_json::Map::<String, serde_json::Value>::deserialize(d)?;
    let font = fields.remove("terminal_font");
    let quality = fields.remove("rdp_quality");
    if font.is_some() || quality.is_some() {
        fields.insert("copy_on_select".into(), true.into());
    }
    serde_json::from_value(fields.into()).map_err(serde::de::Error::custom)
}
impl Default for Database {
    fn default() -> Self {
        Self {
            version: 1,
            dynamic_groups: Vec::new(),
            recent: Vec::new(),
            profiles: Vec::new(),
            accounts: Vec::new(),
            folders: BTreeSet::new(),
            folder_tags: Default::default(),
            settings: Settings::default(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pins {
    pub version: u8,
    pub entries: Vec<Pin>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pin {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
}

/// Only portable session metadata: no accounts, credentials, pins, settings or local IDs.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MetadataExport {
    pub(crate) format: String,
    pub(crate) folders: BTreeSet<String>,
    pub(crate) sessions: Vec<SessionFields>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<portico_model::SessionIcon>,
    #[serde(
        default,
        skip_serializing_if = "portico_model::rdp::Resolution::is_default"
    )]
    pub resolution: portico_model::rdp::Resolution,
    #[serde(
        default,
        skip_serializing_if = "portico_model::rdp::Options::is_default"
    )]
    pub rdp_options: portico_model::rdp::Options,
    pub name: String,
    pub folder: String,
    pub protocol: ProtocolKey,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Free-form labels for filtering; normalized on save, never secret.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProtocolKey {
    Ssh,
    Telnet,
    Rdp,
}

impl From<Protocol> for ProtocolKey {
    fn from(p: Protocol) -> Self {
        match p {
            Protocol::Ssh => Self::Ssh,
            Protocol::Telnet => Self::Telnet,
            Protocol::Rdp => Self::Rdp,
        }
    }
}

impl From<ProtocolKey> for Protocol {
    fn from(p: ProtocolKey) -> Self {
        match p {
            ProtocolKey::Ssh => Self::Ssh,
            ProtocolKey::Telnet => Self::Telnet,
            ProtocolKey::Rdp => Self::Rdp,
        }
    }
}

/// Tags as stored: lower-cased, de-duplicated in order, at most 16 of them,
/// each at most 24 chars. Mirrors the UI parser so a draft and a reloaded
/// profile show the same labels.
pub(crate) const MAX_TAGS: usize = 16;
pub(crate) const MAX_TAG_CHARS: usize = 24;

pub(crate) fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            continue;
        }
        // A leading `#` is the search shorthand, not part of the stored tag, so
        // "смена" and "#Смена" are the same tag. Older profiles and imports
        // carry `##Тест` and `# #Второй`, where a space follows the hash, so
        // the shorthand and the spaces after it are all dropped. `chars().take()`
        // can only stop on a UTF-8 boundary and may leave a trailing space,
        // which is not part of a tag either.
        let lowered = trimmed.to_lowercase();
        let without_hash = lowered.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        let tag: String = without_hash.chars().take(MAX_TAG_CHARS).collect();
        let tag = tag.trim_end();
        if tag.is_empty() || out.iter().any(|existing| existing == tag) {
            continue;
        }
        out.push(tag.to_string());
        if out.len() == MAX_TAGS {
            break;
        }
    }
    out
}

fn check_tags(tags: &[String]) -> Result<()> {
    if tags.len() > MAX_TAGS
        || tags.iter().any(|t| {
            t.is_empty() || t.chars().count() > MAX_TAG_CHARS || t.chars().any(char::is_control)
        })
    {
        return Err(Error::InvalidInput("tags"));
    }
    Ok(())
}

impl SessionFields {
    pub fn import_identity(&self) -> Self {
        Self {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            ..self.clone()
        }
    }
    pub fn from_draft(draft: ProfileDraft) -> Result<Self> {
        let fields = Self {
            name: draft.name.trim().into(),
            folder: folder_path(&draft.folder)?,
            icon: draft.icon,
            resolution: draft.resolution,
            rdp_options: draft.rdp_options,
            protocol: draft.protocol.into(),
            host: draft.host.trim().into(),
            port: draft.port,
            username: draft.username,
            tags: normalize_tags(&draft.tags),
        };
        fields.validate()?;
        Ok(fields)
    }

    pub fn validate(&self) -> Result<()> {
        check_name(&self.name, 1024)?;
        if folder_path(&self.folder)? != self.folder {
            return Err(Error::InvalidInput("folder"));
        }
        check_host(&self.host, self.port)?;
        check_username(&self.username, false)?;
        // Reject instead of silently rewriting: a stored file is already normalized.
        check_tags(&self.tags)
    }

    pub fn matches(&self, protocol: Protocol, host: &str, port: u16, username: &str) -> bool {
        self.protocol == protocol.into()
            && self.host == host
            && self.port == port
            && self.username == username
    }

    pub fn password_binding(
        &self,
        id: &str,
        gateway: Option<&portico_model::GatewayRef>,
    ) -> Vec<u8> {
        if let Some(g) = gateway {
            return serde_json::to_vec(&(
                "portico.profile.jump.v1",
                id,
                g,
                self.protocol,
                &self.host,
                self.port,
                &self.username,
            ))
            .expect("primitive fields");
        }
        // Metadata only; domain separator and exact destination prevent ciphertext transplant.
        serde_json::to_vec(&(
            "portico.profile.password.v1",
            id,
            self.protocol,
            &self.host,
            self.port,
            &self.username,
        ))
        .expect("serializing a primitive tuple cannot fail")
    }

    pub fn supports_book(&self) -> bool {
        matches!(self.protocol, ProtocolKey::Ssh | ProtocolKey::Rdp)
    }
}

impl Profile {
    pub fn meta(&self) -> ProfileMeta {
        let f = &self.fields;
        ProfileMeta {
            icon: f.icon,
            resolution: f.resolution,
            rdp_options: f.rdp_options,
            gateway: self.gateway.clone(),
            tags: f.tags.clone(),
            id: self.id.clone(),
            name: f.name.clone(),
            folder: f.folder.clone(),
            protocol: f.protocol.into(),
            host: f.host.clone(),
            port: f.port,
            username: f.username.clone(),
            has_password: self.password.is_some(),
        }
    }

    pub fn use_password<T>(&self, callback: impl FnOnce(Option<&str>) -> T) -> Result<T> {
        if let Some(credential) = &self.password {
            credential.use_for(
                &self
                    .fields
                    .password_binding(&self.id, self.gateway.as_deref()),
                |value| callback(Some(value)),
            )
        } else {
            Ok(callback(None))
        }
    }
}

pub(crate) fn account_binding(meta: &AccountMeta) -> Vec<u8> {
    serde_json::to_vec(&("portico.account.password.v1", &meta.id, &meta.username))
        .expect("serializing a string tuple cannot fail")
}

pub(crate) fn validate_database(db: &Database) -> Result<()> {
    if db.version != 1 || !db.settings.valid() {
        return Err(Error::InvalidStore);
    }
    if db.profiles.len() > MAX_ROWS || db.accounts.len() > MAX_ROWS || db.folders.len() > MAX_ROWS {
        return Err(Error::Limit);
    }
    for (i, group) in db.dynamic_groups.iter().enumerate() {
        if !group.can_add_to(&db.dynamic_groups[..i]) {
            return Err(Error::InvalidStore);
        }
    }
    let mut ids = HashSet::new();
    for row in &db.profiles {
        check_id(&row.id)?;
        if !ids.insert(&row.id) {
            return Err(Error::InvalidStore);
        }
        row.fields.validate()?;
        if row.password.is_some() {
            check_username(&row.fields.username, true)?;
        }
    }
    let mut recorded = HashSet::new();
    if db.recent.len() > portico_model::RECENT_LIMIT
        || db
            .recent
            .iter()
            .any(|(id, _)| !ids.contains(id) || !recorded.insert(id))
    {
        return Err(Error::InvalidStore);
    }
    let by_id: std::collections::HashMap<_, _> =
        db.profiles.iter().map(|p| (p.id.as_str(), p)).collect();
    for row in &db.profiles {
        if let Some(g) = &row.gateway {
            let peer = by_id
                .get(g.id.as_str())
                .ok_or(Error::InvalidInput("SSH gateway in use or missing"))?;
            if row.fields.protocol != ProtocolKey::Ssh
                || row.id == g.id
                || peer.gateway != g.via
                || g.via.as_ref().is_some_and(|first| {
                    first.via.is_some()
                        || first.id == row.id
                        || (row.fields.host.eq_ignore_ascii_case(&first.host)
                            && row.fields.port == first.port)
                })
                || !peer
                    .fields
                    .matches(Protocol::Ssh, &g.host, g.port, &g.username)
                || (row.fields.host.eq_ignore_ascii_case(&g.host) && row.fields.port == g.port)
            {
                return Err(Error::InvalidInput("SSH gateway identity or chain"));
            }
        }
    }
    let mut names = HashSet::new();
    for account in &db.accounts {
        let meta = &account.meta;
        check_id(&meta.id)?;
        check_username(&meta.username, true)?;
        check_name(&meta.name, 160)?;
        if !ids.insert(&meta.id) || !names.insert(meta.name.to_lowercase()) {
            return Err(Error::InvalidStore);
        }
    }
    for folder in &db.folders {
        if folder.is_empty() || folder_path(folder)? != *folder {
            return Err(Error::InvalidInput("folder"));
        }
    }
    for (path, tags) in &db.folder_tags {
        if !db.folders.contains(path) || tags.is_empty() || normalize_tags(tags) != *tags {
            return Err(Error::InvalidStore);
        }
        check_tags(tags)?;
    }
    if folder_set(db).len() > MAX_ROWS {
        return Err(Error::Limit);
    }
    Ok(())
}

pub(crate) fn validate_pins(pins: &Pins) -> Result<()> {
    if pins.version != 1 || pins.entries.len() > MAX_ROWS {
        return Err(Error::InvalidStore);
    }
    let mut endpoints = HashSet::new();
    for pin in &pins.entries {
        check_host(&pin.host, pin.port)?;
        check_fingerprint(&pin.fingerprint)?;
        if !endpoints.insert((&pin.host, pin.port)) {
            return Err(Error::InvalidStore);
        }
    }
    Ok(())
}

pub(crate) fn check_fingerprint(fp: &str) -> Result<()> {
    let b64 = fp
        .strip_prefix("SHA256:")
        .ok_or(Error::InvalidInput("SSH fingerprint"))?;
    if b64.len() != 43
        || !b64
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        || !b"AEIMQUYcgkosw048".contains(&b64.as_bytes()[42])
    {
        return Err(Error::InvalidInput("SSH fingerprint"));
    }
    Ok(())
}

pub(crate) fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    if id.len() != 36
        || !Uuid::parse_str(id).is_ok_and(|uuid| {
            uuid.get_version_num() == 4
                && uuid.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == id
        })
    {
        return Err(Error::InvalidInput("identifier"));
    }
    Ok(())
}

pub(crate) fn account_index(db: &Database, id: &str) -> Result<usize> {
    check_id(id)?;
    db.accounts
        .iter()
        .position(|a| a.meta.id == id)
        .ok_or(Error::NotFound)
}

pub(crate) fn profile_index(db: &Database, id: &str) -> Result<usize> {
    check_id(id)?;
    db.profiles
        .iter()
        .position(|r| r.id == id)
        .ok_or(Error::NotFound)
}

pub(crate) fn check_name(name: &str, max_chars: usize) -> Result<()> {
    if name.is_empty()
        || name.trim() != name
        || name.chars().count() > max_chars
        || !name.chars().all(safe_text)
    {
        return Err(Error::InvalidInput("name"));
    }
    Ok(())
}

fn safe_text(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn check_username(username: &str, required: bool) -> Result<()> {
    if (required && username.trim().is_empty())
        || username.chars().count() > 256
        || !username.chars().all(safe_text)
    {
        return Err(Error::InvalidInput("username"));
    }
    Ok(())
}

pub(crate) fn check_host(host: &str, port: u16) -> Result<()> {
    // One rule for both directions: the record parser drops rows the store
    // could not have written, so the shape lives in the model.
    if portico_model::pins::host_ok(host, port) {
        Ok(())
    } else {
        Err(Error::InvalidInput("endpoint"))
    }
}

pub(crate) fn check_segment(segment: &str) -> Result<()> {
    if matches!(segment, "." | "..") || segment.contains(['/', '\\']) {
        return Err(Error::InvalidInput("folder segment"));
    }
    check_name(segment, 1024)
}

pub(crate) fn folder_path(path: &str) -> Result<String> {
    if path.chars().count() > 2048 {
        return Err(Error::Limit);
    }
    let parts: Vec<_> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if parts.len() > 32 {
        return Err(Error::Limit);
    }
    for part in &parts {
        check_segment(part)?;
    }
    Ok(parts.join("/"))
}

pub(crate) fn within(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

pub(crate) fn join_folder(parent: &str, segment: &str) -> String {
    if parent.is_empty() {
        segment.into()
    } else {
        format!("{parent}/{segment}")
    }
}

pub(crate) fn folder_set(db: &Database) -> BTreeSet<&str> {
    let mut folders = BTreeSet::new();
    for path in db
        .folders
        .iter()
        .chain(db.profiles.iter().map(|r| &r.fields.folder))
    {
        if !path.is_empty() {
            for (i, _) in path.match_indices('/') {
                folders.insert(&path[..i]);
            }
            folders.insert(path);
        }
    }
    folders
}

#[cfg(test)]
mod tags_tests {
    use super::*;

    fn legacy_json() -> serde_json::Value {
        serde_json::json!({
            "name": "web",
            "folder": "servers",
            "protocol": "ssh",
            "host": "example.invalid",
            "port": 22,
            "username": "alice",
        })
    }

    fn fields(tags: &[&str]) -> SessionFields {
        SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: "web".into(),
            folder: "servers".into(),
            protocol: ProtocolKey::Ssh,
            host: "example.invalid".into(),
            port: 22,
            username: "alice".into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
        }
    }

    #[test]
    fn legacy_json_without_tags_loads_empty() {
        let f: SessionFields = serde_json::from_value(legacy_json()).expect("legacy profile");
        assert!(f.tags.is_empty());
        assert!(f.validate().is_ok());
    }

    #[test]
    fn cyrillic_tags_round_trip_and_empty_ones_are_not_written() {
        let mut value = legacy_json();
        value["tags"] = serde_json::json!(["сервер", "backup"]);
        let f: SessionFields = serde_json::from_value(value).expect("tags");
        assert_eq!(f.tags, vec!["сервер".to_string(), "backup".to_string()]);
        let text = serde_json::to_string(&f).expect("serialize");
        assert!(text.contains("сервер"));
        assert_eq!(
            serde_json::from_str::<SessionFields>(&text).expect("reload"),
            f
        );

        let text = serde_json::to_string(&fields(&[])).expect("serialize");
        assert!(
            !text.contains("tags"),
            "empty tags must not be written: {text}"
        );
    }

    #[test]
    fn normalize_trims_lowercases_truncates_dedupes_and_caps() {
        let long = "б".repeat(30);
        let raw: Vec<String> = vec![
            "  База ".into(),
            "база".into(),
            long.clone(),
            "a\u{7}b".into(),
            String::new(),
        ];
        let out = normalize_tags(&raw);
        assert_eq!(out[0], "база");
        assert_eq!(out[1].chars().count(), MAX_TAG_CHARS);
        assert_eq!(out.len(), 2, "{out:?}");

        let many: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
        assert_eq!(normalize_tags(&many).len(), MAX_TAGS);
    }

    #[test]
    fn normalize_strips_repeated_hashes_and_trailing_space_after_truncation() {
        // `#` — шорткат поиска, а не часть метки: `##Тест` и `# #Второй`
        // приходят из старых профилей и из импорта, где пробел стоит после
        // хеша. Обрезка до `MAX_TAG_CHARS` может оставить хвостовой пробел,
        // но он не часть метки.
        let truncated = format!("{} b", "a".repeat(MAX_TAG_CHARS - 1));
        let raw: Vec<String> = vec!["##Тест".into(), "# #Второй".into(), truncated];
        let out = normalize_tags(&raw);
        assert_eq!(
            out,
            vec![
                "тест".to_string(),
                "второй".to_string(),
                "a".repeat(MAX_TAG_CHARS - 1),
            ],
            "{out:?}"
        );
        // Повторная нормализация уже сохранённых меток ничего не меняет.
        assert_eq!(normalize_tags(&out), out);
    }

    #[test]
    fn validate_rejects_out_of_bounds_tags() {
        let seventeen: Vec<String> = (0..17).map(|i| format!("t{i}")).collect();
        let too_long = vec!["я".repeat(MAX_TAG_CHARS + 1)];
        for tags in [
            seventeen,
            too_long,
            vec!["a\u{7}b".to_string()],
            vec![String::new()],
        ] {
            assert!(
                matches!(
                    fields_ref(&tags).validate(),
                    Err(Error::InvalidInput("tags"))
                ),
                "{tags:?}"
            );
        }
        assert!(fields(&["ok"]).validate().is_ok());
    }

    fn fields_ref(tags: &[String]) -> SessionFields {
        let mut f = fields(&[]);
        f.tags = tags.to_vec();
        f
    }
}
