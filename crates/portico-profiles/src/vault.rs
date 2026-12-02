use serde::{Deserialize, Serialize};
#[cfg(windows)]
use zeroize::Zeroizing;

use crate::{Error, Result};

const MAX_PASSWORD: usize = 65_536;
const MAX_ATTESTATION: usize = 4096;
#[cfg(windows)]
const ATTESTATION_MARKER: &[u8] = b"portico:verified-credential:v2";

#[cfg(all(test, windows))]
thread_local! {
    static PASSWORD_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn valid_password(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_PASSWORD && !value.contains('\0')
}

/// Private, versioned ciphertext. Never implement Debug for this type.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    version: u8,
    dpapi: Vec<u8>,
    attestation: Vec<u8>,
}

impl Credential {
    pub(crate) fn seal(value: &str, binding: &[u8]) -> Result<Self> {
        if !valid_password(value) {
            return Err(Error::InvalidInput("password"));
        }
        #[cfg(windows)]
        {
            let dpapi = windows_dpapi::encrypt_data(
                value.as_bytes(),
                windows_dpapi::Scope::User,
                Some(binding),
            )
            .map_err(|_| Error::VaultUnavailable)?;
            let mut envelope = Self {
                version: 2,
                dpapi,
                attestation: Vec::new(),
            };
            // Attest only blobs that were actually unlockable when created.
            if !envelope.use_for(binding, |opened| opened == value)? {
                return Err(Error::VaultUnavailable);
            }
            envelope.attestation = windows_dpapi::encrypt_data(
                ATTESTATION_MARKER,
                windows_dpapi::Scope::User,
                Some(&envelope.attestation_entropy(binding)),
            )
            .map_err(|_| Error::VaultUnavailable)?;
            envelope.verify(binding)?;
            Ok(envelope)
        }
        #[cfg(not(windows))]
        {
            let _ = binding;
            Err(Error::VaultUnavailable)
        }
    }

    fn validate_blob(&self) -> Result<()> {
        if self.version != 2 || self.dpapi.is_empty() || self.dpapi.len() > MAX_PASSWORD + 4096 {
            return Err(Error::InvalidStore);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn attestation_entropy(&self, binding: &[u8]) -> Vec<u8> {
        // DPAPI additional entropy binds the fixed marker to these exact bytes.
        // This distinct entropy domain cannot collide with the password's JSON tuple.
        let mut entropy = b"portico.credential.attestation.v2\0".to_vec();
        entropy.extend_from_slice(&(binding.len() as u64).to_le_bytes());
        entropy.extend_from_slice(binding);
        entropy.extend_from_slice(&self.dpapi);
        entropy
    }

    /// Validate the ciphertext and destination without passing password data to DPAPI.
    pub(crate) fn verify(&self, binding: &[u8]) -> Result<()> {
        self.validate_blob()?;
        if self.attestation.is_empty() || self.attestation.len() > MAX_ATTESTATION {
            return Err(Error::InvalidStore);
        }
        #[cfg(windows)]
        {
            let marker = Zeroizing::new(
                windows_dpapi::decrypt_data(
                    &self.attestation,
                    windows_dpapi::Scope::User,
                    Some(&self.attestation_entropy(binding)),
                )
                .map_err(|_| Error::CredentialLocked)?,
            );
            if marker.as_slice() != ATTESTATION_MARKER {
                return Err(Error::CredentialLocked);
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = binding;
            Err(Error::VaultUnavailable)
        }
    }

    pub(crate) fn use_for<T>(&self, binding: &[u8], callback: impl FnOnce(&str) -> T) -> Result<T> {
        self.validate_blob()?;
        #[cfg(windows)]
        {
            #[cfg(test)]
            PASSWORD_OPENS.with(|count| count.set(count.get() + 1));
            let bytes = Zeroizing::new(
                windows_dpapi::decrypt_data(&self.dpapi, windows_dpapi::Scope::User, Some(binding))
                    .map_err(|_| Error::CredentialLocked)?,
            );
            let plaintext = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidStore)?;
            if !valid_password(plaintext) {
                return Err(Error::InvalidStore);
            }
            Ok(callback(plaintext))
        }
        #[cfg(not(windows))]
        {
            let _ = (binding, callback);
            Err(Error::VaultUnavailable)
        }
    }

    pub(crate) fn copy_for(&self, source: &[u8], destination: &[u8]) -> Result<Self> {
        self.use_for(source, |value| Self::seal(value, destination))?
    }
}

#[cfg(all(test, windows))]
mod tests;
