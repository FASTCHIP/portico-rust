//! RDP pins cannot be read as SSH keys, included in metadata exports or overwritten on reconnect.
use super::*;
const FILE: &str = "rdp-leaves-v1.json";
pub(super) struct Trust {
    pins: Pins,
    raw: Option<Vec<u8>>,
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
        Ok(Self { pins, raw })
    }
    pub(super) fn unchanged(&self, root: &Path) -> Result<bool> {
        Ok(storage::read_raw(&root.join(FILE))? == self.raw)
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
}
