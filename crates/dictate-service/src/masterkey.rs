//! Master-key custody (SPEC §9.2).
//!
//! The master key is random. It is kept in the OS credential store when one
//! is available. Otherwise (headless Linux without Secret Service, or a user
//! who opts in) it is wrapped with a key derived from a passphrase with
//! Argon2id and stored in `master.key.json`. The plaintext key is never
//! written to disk.

use dictate_core::{DictateError, Result};
use dictate_crypto::{Key, KeyStore, WrappedKey};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const KEY_NAME: &str = "master";
const FILE: &str = "master.key.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    OsKeychain,
    Passphrase,
}

pub enum Unlock {
    Ready(Key, KeySource),
    /// A passphrase is required (first run without a keychain, or a library
    /// that was set up with a passphrase).
    NeedsPassphrase {
        first_run: bool,
    },
}

#[derive(Serialize, Deserialize)]
struct PassFile {
    v: u32,
    salt: String,
    wrapped: String,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// Resolve the master key without user interaction where possible.
pub fn open(data_dir: &Path, keystore: Option<&dyn KeyStore>) -> Result<Unlock> {
    let pass_file = file(data_dir);
    if pass_file.exists() {
        return Ok(Unlock::NeedsPassphrase { first_run: false });
    }
    if let Some(ks) = keystore {
        match ks.get_or_create(KEY_NAME) {
            Ok(k) => return Ok(Unlock::Ready(k, KeySource::OsKeychain)),
            Err(e) => {
                tracing::warn!(code = %e.code(), "OS keychain unavailable; passphrase required")
            }
        }
    }
    Ok(Unlock::NeedsPassphrase {
        first_run: !data_dir.join("dictate.db").exists(),
    })
}

/// Unlock with a passphrase, creating the wrapped key on first use.
pub fn unlock_with_passphrase(data_dir: &Path, passphrase: &str) -> Result<Key> {
    if passphrase.chars().count() < 8 {
        return Err(DictateError::Crypto(
            "passphrase must be at least 8 characters".into(),
        ));
    }
    let path = file(data_dir);
    if path.exists() {
        let pf: PassFile = serde_json::from_slice(&std::fs::read(&path)?)
            .map_err(|_| DictateError::Crypto("key file corrupt".into()))?;
        let salt: [u8; 16] = hex::decode(&pf.salt)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| DictateError::Crypto("key file corrupt".into()))?;
        let wrapped = WrappedKey::from_bytes(
            &hex::decode(&pf.wrapped)
                .map_err(|_| DictateError::Crypto("key file corrupt".into()))?,
        )?;
        let kek = Key::from_passphrase(passphrase, &salt)?;
        return kek
            .unwrap_key(&wrapped)
            .map_err(|_| DictateError::Crypto("wrong passphrase".into()));
    }
    std::fs::create_dir_all(data_dir)?;
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&Key::generate().as_bytes()[..16]);
    let kek = Key::from_passphrase(passphrase, &salt)?;
    let master = Key::generate();
    let pf = PassFile {
        v: 1,
        salt: hex::encode(salt),
        wrapped: hex::encode(kek.wrap(&master)?.to_bytes()),
    };
    let body = serde_json::to_vec_pretty(&pf).map_err(|e| DictateError::Internal(e.to_string()))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &path)?;
    Ok(master)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_crypto::MemoryKeyStore;

    #[test]
    fn keychain_then_passphrase() -> Result<()> {
        let d = tempfile::tempdir()?;
        let ks = MemoryKeyStore::default();
        let Unlock::Ready(k1, KeySource::OsKeychain) = open(d.path(), Some(&ks))? else {
            return Err(DictateError::Internal("expected keychain".into()));
        };
        let Unlock::Ready(k2, _) = open(d.path(), Some(&ks))? else {
            return Err(DictateError::Internal("expected keychain".into()));
        };
        assert_eq!(k1.as_bytes(), k2.as_bytes());

        let d2 = tempfile::tempdir()?;
        assert!(matches!(
            open(d2.path(), None)?,
            Unlock::NeedsPassphrase { first_run: true }
        ));
        assert!(unlock_with_passphrase(d2.path(), "short").is_err());
        let a = unlock_with_passphrase(d2.path(), "correct horse battery")?;
        assert!(matches!(
            open(d2.path(), Some(&ks))?,
            Unlock::NeedsPassphrase { first_run: false }
        ));
        let b = unlock_with_passphrase(d2.path(), "correct horse battery")?;
        assert_eq!(a.as_bytes(), b.as_bytes());
        assert!(unlock_with_passphrase(d2.path(), "wrong horse battery").is_err());
        Ok(())
    }
}
