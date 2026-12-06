//! Abstraction over the OS credential store (Keychain, Windows Credential
//! Manager / DPAPI, Secret Service). The master key never touches disk in
//! plaintext.

use crate::keys::Key;
use dictate_core::{DictateError, Result};
use std::collections::HashMap;
use std::sync::Mutex;

pub trait KeyStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Key>>;
    fn put(&self, name: &str, key: &Key) -> Result<()>;
    fn delete(&self, name: &str) -> Result<()>;

    /// Fetch the named key, creating and storing a fresh one if absent.
    fn get_or_create(&self, name: &str) -> Result<Key> {
        if let Some(k) = self.get(name)? {
            return Ok(k);
        }
        let k = Key::generate();
        self.put(name, &k)?;
        Ok(k)
    }
}

/// In-memory store for tests and for the "passphrase only" mode.
#[derive(Default)]
pub struct MemoryKeyStore {
    inner: Mutex<HashMap<String, Key>>,
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, name: &str) -> Result<Option<Key>> {
        let g = self
            .inner
            .lock()
            .map_err(|_| DictateError::Internal("keystore poisoned".into()))?;
        Ok(g.get(name).cloned())
    }
    fn put(&self, name: &str, key: &Key) -> Result<()> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| DictateError::Internal("keystore poisoned".into()))?;
        g.insert(name.to_string(), key.clone());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<()> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| DictateError::Internal("keystore poisoned".into()))?;
        g.remove(name);
        Ok(())
    }
}

#[cfg(feature = "os-keyring")]
pub use os::OsKeyStore;

#[cfg(feature = "os-keyring")]
mod os {
    use super::*;

    /// Stores keys as hex secrets under service `dev.dictate.app`.
    pub struct OsKeyStore {
        service: String,
    }

    impl OsKeyStore {
        pub fn new(service: impl Into<String>) -> Self {
            Self {
                service: service.into(),
            }
        }
        fn entry(&self, name: &str) -> Result<keyring::Entry> {
            keyring::Entry::new(&self.service, name)
                .map_err(|e| DictateError::Crypto(format!("keystore: {e}")))
        }
    }

    impl KeyStore for OsKeyStore {
        fn get(&self, name: &str) -> Result<Option<Key>> {
            match self.entry(name)?.get_password() {
                Ok(hexed) => {
                    let bytes = hex::decode(hexed)
                        .map_err(|_| DictateError::Crypto("keystore entry corrupt".into()))?;
                    let arr: [u8; 32] = bytes
                        .try_into()
                        .map_err(|_| DictateError::Crypto("keystore entry wrong length".into()))?;
                    Ok(Some(Key::from_bytes(arr)))
                }
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(DictateError::Crypto(format!("keystore: {e}"))),
            }
        }
        fn put(&self, name: &str, key: &Key) -> Result<()> {
            self.entry(name)?
                .set_password(&hex::encode(key.as_bytes()))
                .map_err(|e| DictateError::Crypto(format!("keystore: {e}")))
        }
        fn delete(&self, name: &str) -> Result<()> {
            match self.entry(name)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(DictateError::Crypto(format!("keystore: {e}"))),
            }
        }
    }
}
