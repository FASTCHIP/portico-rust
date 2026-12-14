//! RDP pins cannot be read as SSH keys, included in metadata exports or overwritten on reconnect.
//! The same module owns the one explicit drive grant: a folder is redirected only
//! after the user chose it, and the grant never travels with an exported profile.
use super::*;
use serde::{Deserialize, Serialize};
const FILE: &str = "rdp-leaves-v1.json";
/// Explicit drive redirection consent, one row per profile. Absent file, absent
/// row or an empty entry list all mean "no redirection".
const SHARE_FILE: &str = "rdp-shares-v1.json";
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Share {
    /// Profile identity the consent belongs to; a copy is a different identity.
    profile: String,
    /// Canonical absolute directory, stored as text so a non-UTF-8 path is refused
    /// at grant time instead of being silently re-encoded later.
    root: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Shares {
    version: u8,
    entries: Vec<Share>,
}
pub(super) struct Trust {
    pins: Pins,
    raw: Option<Vec<u8>>,
    shares: Shares,
    raw_shares: Option<Vec<u8>>,
}
fn check_fp(fp: &str) -> Result<()> {
    let hex = fp
        .strip_prefix("SHA256:")
        .ok_or(Error::InvalidInput("RDP certificate fingerprint"))?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::InvalidInput("RDP certificate fingerprint"));
    }
    Ok(())
}
impl Trust {
    pub(super) fn open(root: &Path) -> Result<Self> {
        let raw = storage::read_raw(&root.join(FILE))?;
        let pins: Pins = storage::decode(&raw)?.unwrap_or(Pins {
            version: 1,
            entries: vec![],
        });
        if pins.version != 1 || pins.entries.len() > MAX_ROWS {
            return Err(Error::InvalidStore);
        }
        let mut endpoints = HashSet::new();
        for pin in &pins.entries {
            check_host(&pin.host, pin.port)?;
            check_fp(&pin.fingerprint)?;
            if !endpoints.insert((&pin.host, pin.port)) {
                return Err(Error::InvalidStore);
            }
        }
        let raw_shares = storage::read_raw(&root.join(SHARE_FILE))?;
        let shares: Shares = storage::decode(&raw_shares)?.unwrap_or(Shares {
            version: 1,
            entries: vec![],
        });
        // A hand-edited grant file is a corrupt store, not a wider permission: the
        // shape is checked here, the directory itself at connect time.
        if shares.version != 1 || shares.entries.len() > MAX_ROWS {
            return Err(Error::InvalidStore);
        }
        let mut granted = HashSet::new();
        for share in &shares.entries {
            if share.profile.is_empty() || share.profile.len() > 64 {
                return Err(Error::InvalidStore);
            }
            let path = Path::new(&share.root);
            if !path.is_absolute() || share.root.len() > 4096 {
                return Err(Error::InvalidStore);
            }
            if !granted.insert(share.profile.as_str()) {
                return Err(Error::InvalidStore);
            }
        }
        Ok(Self {
            pins,
            raw,
            shares,
            raw_shares,
        })
    }
    pub(super) fn unchanged(&self, root: &Path) -> Result<bool> {
        Ok(storage::read_raw(&root.join(FILE))? == self.raw
            && storage::read_raw(&root.join(SHARE_FILE))? == self.raw_shares)
    }
}
impl Store {
    pub fn rdp_pin(&self, host: &str, port: u16) -> Result<Option<&str>> {
        check_host(host, port)?;
        self.check_unchanged()?;
        Ok(self
            .rdp
            .pins
            .entries
            .iter()
            .find(|p| p.host == host && p.port == port)
            .map(|p| p.fingerprint.as_str()))
    }
    /// Rows for the trust page, sorted by host and then port so the window
    /// never invents its own order. The whole fingerprint is returned because
    /// the user must be able to compare it with the administrator; the window
    /// decides how much of it to show.
    pub fn rdp_pins(&self) -> Result<Vec<(String, u16, String)>> {
        self.check_unchanged()?;
        let mut rows: Vec<(String, u16, String)> = self
            .rdp
            .pins
            .entries
            .iter()
            .map(|p| (p.host.clone(), p.port, p.fingerprint.clone()))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        Ok(rows)
    }
    /// Forgets one pinned certificate. `expected` is the fingerprint the user
    /// saw on screen: anything else is refused, so a stale row cannot revoke a
    /// certificate that was replaced after the list was drawn.
    pub fn forget_rdp_pin(&mut self, host: &str, port: u16, expected: &str) -> Result<()> {
        check_fp(expected)?;
        let current = self.rdp_pin(host, port)?.ok_or(Error::NotFound)?;
        if current != expected {
            return Err(Error::PinConflict);
        }
        let mut next = self.rdp.pins.clone();
        next.entries.retain(|p| !(p.host == host && p.port == port));
        // An empty trust file is kept: it records that the user revoked the
        // last pin, and the next open stays valid without recreating a file.
        self.rdp.raw = Some(storage::replace(&self.root, FILE, &next, true)?);
        self.rdp.pins = next;
        Ok(())
    }
    pub fn pin_rdp_leaf(&mut self, host: &str, port: u16, fp: &str) -> Result<()> {
        check_fp(fp)?;
        if let Some(old) = self.rdp_pin(host, port)? {
            return if fp == old {
                Ok(())
            } else {
                Err(Error::PinConflict)
            };
        }
        if self.rdp.pins.entries.len() >= MAX_ROWS {
            return Err(Error::Limit);
        }
        let mut next = self.rdp.pins.clone();
        next.entries.push(Pin {
            host: host.to_owned(),
            port,
            fingerprint: fp.to_owned(),
        });
        self.rdp.raw = Some(storage::replace(
            &self.root,
            FILE,
            &next,
            self.rdp.raw.is_some(),
        )?);
        self.rdp.pins = next;
        Ok(())
    }

    /// The one directory this profile may redirect, or `None`. An absent row is a
    /// refusal, not "the whole disk": consent belongs to this profile id only and
    /// is never inherited by a copy, an import or a reconnect.
    pub fn rdp_share(&self, id: &str) -> Result<Option<PathBuf>> {
        self.check_unchanged()?;
        Ok(self
            .rdp
            .shares
            .entries
            .iter()
            .find(|s| s.profile == id)
            .map(|s| PathBuf::from(&s.root)))
    }

    /// Record an explicit choice of one existing directory for this RDP profile.
    /// The path is canonicalized at the moment of the choice, so a later symlink
    /// swap or `..` in a stored string cannot widen what the peer reaches; a
    /// relative path, a missing directory or a plain file is refused instead of
    /// being remembered.
    pub fn set_rdp_share(&mut self, id: &str, root: &Path) -> Result<()> {
        self.check_unchanged()?;
        let index = profile_index(&self.db, id)?;
        if self.db.profiles[index].fields.protocol != ProtocolKey::Rdp {
            return Err(Error::InvalidInput("RDP share profile"));
        }
        if !root.is_absolute() {
            return Err(Error::InvalidInput("RDP share path"));
        }
        let canonical =
            std::fs::canonicalize(root).map_err(|_| Error::InvalidInput("RDP share path"))?;
        if !canonical.is_dir() {
            return Err(Error::InvalidInput("RDP share path"));
        }
        let text = canonical
            .to_str()
            .ok_or(Error::InvalidInput("RDP share path"))?
            .to_owned();
        let mut next = self.rdp.shares.clone();
        next.entries.retain(|s| s.profile != id);
        if next.entries.len() >= MAX_ROWS {
            return Err(Error::Limit);
        }
        next.entries.push(Share {
            profile: id.to_owned(),
            root: text,
        });
        self.rdp.raw_shares = Some(storage::replace(
            &self.root,
            SHARE_FILE,
            &next,
            self.rdp.raw_shares.is_some(),
        )?);
        self.rdp.shares = next;
        Ok(())
    }

    /// Revoke the consent. Revoking a profile that never had one writes nothing;
    /// revoking the last one keeps the empty file, so the decision is on disk.
    pub fn clear_rdp_share(&mut self, id: &str) -> Result<()> {
        self.check_unchanged()?;
        if !self.rdp.shares.entries.iter().any(|s| s.profile == id) {
            return Ok(());
        }
        let mut next = self.rdp.shares.clone();
        next.entries.retain(|s| s.profile != id);
        self.rdp.raw_shares = Some(storage::replace(&self.root, SHARE_FILE, &next, true)?);
        self.rdp.shares = next;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_cross_protocol_or_endpoint_trust_and_no_replacement() {
        let home = tempfile::tempdir().unwrap();
        let a = format!("SHA256:{}", "a".repeat(64));
        let b = format!("SHA256:{}", "b".repeat(64));
        {
            let mut s = Store::open(home.path()).unwrap();
            assert!(
                s.pin_rdp_leaf("localhost", 3389, &a.to_uppercase())
                    .is_err()
            );
            s.pin_rdp_leaf("localhost", 3389, &a).unwrap();
            assert!(s.pin_rdp_leaf("localhost", 3389, &b).is_err());
            assert!(s.ssh_pin("localhost", 3389).unwrap().is_none());
            assert!(s.rdp_pin("127.0.0.1", 3389).unwrap().is_none());
            assert!(s.rdp_pin("localhost", 3390).unwrap().is_none());
            assert!(
                !serde_json::to_string(&s.export_metadata().unwrap())
                    .unwrap()
                    .contains(&a)
            );
        }
        let s = Store::open(home.path()).unwrap();
        assert_eq!(s.rdp_pin("localhost", 3389).unwrap(), Some(a.as_str()));
        std::fs::write(home.path().join(FILE), b"{}").unwrap();
        assert!(s.rdp_pin("localhost", 3389).is_err());
    }
    #[test]
    fn pins_are_listed_sorted_and_forgotten_only_on_an_exact_match() {
        let home = tempfile::tempdir().unwrap();
        let a = format!("SHA256:{}", "a".repeat(64));
        let b = format!("SHA256:{}", "b".repeat(64));
        let c = format!("SHA256:{}", "c".repeat(64));
        {
            let mut s = Store::open(home.path()).unwrap();
            // An empty store lists nothing and creates no file, so a read-only
            // security page never touches the disk.
            assert!(s.rdp_pins().unwrap().is_empty());
            assert!(matches!(
                s.forget_rdp_pin("localhost", 3389, &a),
                Err(Error::NotFound)
            ));
            assert!(!home.path().join(FILE).exists());
            s.pin_rdp_leaf("localhost", 3389, &a).unwrap();
            s.pin_rdp_leaf("127.0.0.1", 3390, &b).unwrap();
            s.pin_rdp_leaf("localhost", 3388, &c).unwrap();
            // Sorted by host, then port: the UI does not sort flags on its own.
            assert_eq!(
                s.rdp_pins().unwrap(),
                vec![
                    ("127.0.0.1".to_owned(), 3390, b.clone()),
                    ("localhost".to_owned(), 3388, c.clone()),
                    ("localhost".to_owned(), 3389, a.clone()),
                ]
            );
            // A row for the same endpoint with another fingerprint is refused,
            // so a stale row from a screen cannot revoke the wrong certificate.
            assert!(matches!(
                s.forget_rdp_pin("localhost", 3389, &b),
                Err(Error::PinConflict)
            ));
            assert_eq!(s.rdp_pin("localhost", 3389).unwrap(), Some(a.as_str()));
            s.forget_rdp_pin("localhost", 3389, &a).unwrap();
            assert!(s.rdp_pin("localhost", 3389).unwrap().is_none());
            assert_eq!(s.rdp_pin("localhost", 3388).unwrap(), Some(c.as_str()));
            assert_eq!(s.rdp_pin("127.0.0.1", 3390).unwrap(), Some(b.as_str()));
            assert!(s.ssh_pin("localhost", 3389).unwrap().is_none());
        }
        // The deletion is on disk for the next instance, and no fingerprint
        // reaches the metadata export.
        {
            let s = Store::open(home.path()).unwrap();
            assert!(s.rdp_pin("localhost", 3389).unwrap().is_none());
            assert_eq!(s.rdp_pins().unwrap().len(), 2);
            let export = serde_json::to_string(&s.export_metadata().unwrap()).unwrap();
            assert!(!export.contains(&a) && !export.contains(&b) && !export.contains(&c));
        }
        // The invalid fingerprint is rejected before the file is even read.
        {
            let mut s = Store::open(home.path()).unwrap();
            assert!(matches!(
                s.forget_rdp_pin("localhost", 3388, "sha256:short"),
                Err(Error::InvalidInput(_))
            ));
            assert!(matches!(
                s.forget_rdp_pin("localhost", 3388, &c.to_uppercase()),
                Err(Error::InvalidInput(_))
            ));
            // Port 0 is refused by the same endpoint check as pinning, so the
            // revoke path cannot address a row that could never be created.
            assert!(matches!(
                s.forget_rdp_pin("localhost", 0, &c),
                Err(Error::InvalidInput(_))
            ));
            assert_eq!(s.rdp_pin("localhost", 3388).unwrap(), Some(c.as_str()));
        }
    }
    /// A saved profile row as the window would write it. Passwords are cleared so
    /// these tests exercise the drive grant and nothing else.
    fn profile(store: &mut Store, name: &str, protocol: portico_model::Protocol) -> String {
        store
            .save_profile(
                portico_model::ProfileDraft {
                    icon: None,
                    resolution: Default::default(),
                    rdp_options: Default::default(),
                    gateway: None,
                    id: None,
                    name: name.into(),
                    folder: String::new(),
                    protocol,
                    host: "localhost".into(),
                    port: 3389,
                    username: "synthetic".into(),
                    tags: Vec::new(),
                },
                portico_model::PasswordChange::Clear,
            )
            .unwrap()
            .id
    }
    #[test]
    fn a_drive_is_redirected_only_after_an_explicit_folder_choice() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("store-data");
        let shared = home.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let plain = home.path().join("plain.txt");
        std::fs::write(&plain, b"not a folder").unwrap();
        let canonical = std::fs::canonicalize(&shared).unwrap();
        {
            let mut s = Store::open(&root).unwrap();
            let id = profile(&mut s, "QA RDP", portico_model::Protocol::Rdp);
            let ssh = profile(&mut s, "QA SSH", portico_model::Protocol::Ssh);
            // Deny by default: no row, no file, nothing to announce.
            assert_eq!(s.rdp_share(&id).unwrap(), None);
            assert!(!root.join(SHARE_FILE).exists());
            // A choice that is not an existing folder is refused and leaves no
            // trace: a refusal is not a half-written grant.
            assert!(
                s.set_rdp_share(&id, std::path::Path::new("relative"))
                    .is_err()
            );
            assert!(s.set_rdp_share(&id, &plain).is_err());
            assert!(s.set_rdp_share(&id, &home.path().join("absent")).is_err());
            assert_eq!(s.rdp_share(&id).unwrap(), None);
            assert!(!root.join(SHARE_FILE).exists());
            // The grant belongs to one RDP profile: another protocol cannot hold
            // one, and an unknown identity is refused rather than created.
            assert!(s.set_rdp_share(&ssh, &shared).is_err());
            assert!(s.set_rdp_share("missing-profile", &shared).is_err());
            // What is remembered is the canonical path, not the spelling offered.
            s.set_rdp_share(&id, &shared).unwrap();
            assert_eq!(s.rdp_share(&id).unwrap(), Some(canonical.clone()));
            assert_eq!(s.rdp_share(&ssh).unwrap(), None);
        }
        // The choice is on disk for the next start, and a copy of the profile is a
        // different identity: consent is not inherited by duplication or import.
        {
            let mut s = Store::open(&root).unwrap();
            let id = s
                .snapshot()
                .profiles
                .iter()
                .find(|p| p.name == "QA RDP")
                .unwrap()
                .id
                .clone();
            assert_eq!(s.rdp_share(&id).unwrap(), Some(canonical.clone()));
            let copy = profile(&mut s, "QA RDP copy", portico_model::Protocol::Rdp);
            assert_ne!(copy, id);
            assert_eq!(s.rdp_share(&copy).unwrap(), None);
            // Revoking drops the row and keeps the empty file, so the decision is
            // on disk; revoking a profile that never had a grant writes nothing.
            s.clear_rdp_share(&id).unwrap();
            assert_eq!(s.rdp_share(&id).unwrap(), None);
            assert!(root.join(SHARE_FILE).is_file());
            let before = std::fs::read(root.join(SHARE_FILE)).unwrap();
            s.clear_rdp_share(&copy).unwrap();
            assert_eq!(std::fs::read(root.join(SHARE_FILE)).unwrap(), before);
        }
        // The next start honours the revocation instead of restoring a grant.
        {
            let s = Store::open(&root).unwrap();
            for row in s.snapshot().profiles {
                assert_eq!(s.rdp_share(&row.id).unwrap(), None);
            }
        }
    }
    #[test]
    fn a_second_store_on_the_same_directory_is_refused_until_the_first_is_dropped() {
        let home = tempfile::tempdir().unwrap();
        let a = format!("SHA256:{}", "a".repeat(64));
        {
            let mut s = Store::open(home.path()).unwrap();
            s.pin_rdp_leaf("localhost", 3389, &a).unwrap();
            // A second window must not read or write the same trust file behind
            // this one: the lock is what stops two lists from revoking each
            // other's rows.
            assert!(matches!(Store::open(home.path()), Err(Error::InUse)));
            // An external replacement is refused by the revoke path itself, not
            // only by a read, and the foreign bytes are left untouched.
            std::fs::write(home.path().join(FILE), b"{}").unwrap();
            assert!(matches!(
                s.forget_rdp_pin("localhost", 3389, &a),
                Err(Error::ChangedOnDisk)
            ));
            assert_eq!(std::fs::read(home.path().join(FILE)).unwrap(), b"{}");
        }
        // Once the first instance is gone the directory is usable again, but the
        // foreign file is refused as an invalid store instead of being read as an
        // empty trust list: a rewritten file must not silently drop every pin.
        assert!(matches!(Store::open(home.path()), Err(Error::InvalidStore)));
        std::fs::remove_file(home.path().join(FILE)).unwrap();
        let s = Store::open(home.path()).unwrap();
        assert!(s.rdp_pins().unwrap().is_empty());
    }
}
