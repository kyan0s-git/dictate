use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use dictate_core::{DictateError, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// A 256-bit symmetric key. Zeroed on drop; never printed.
#[derive(Clone, Zeroize, ZeroizeOnDrop, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

impl Key {
    pub fn generate() -> Self {
        let mut k = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut k);
        Self(k)
    }

    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(b)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Short non-secret identifier for logs and file headers.
    pub fn id(&self) -> [u8; 16] {
        let h = blake3::derive_key("dictate key-id v1", &self.0);
        let mut id = [0u8; 16];
        id.copy_from_slice(&h[..16]);
        id
    }

    /// Hex form for SQLCipher `PRAGMA key = "x'...'"`.
    pub fn to_sqlcipher_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// Derive a purpose-bound subkey (e.g. "db", "blob").
    pub fn derive(&self, purpose: &str) -> Key {
        Key(blake3::derive_key(
            &format!("dictate subkey v1 {purpose}"),
            &self.0,
        ))
    }

    /// Wrap `inner` under this key (XChaCha20-Poly1305, random nonce).
    pub fn wrap(&self, inner: &Key) -> Result<WrappedKey> {
        let cipher = XChaCha20Poly1305::new(self.0.as_ref().into());
        let mut nonce = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &inner.0,
                    aad: b"dictate wrap v1",
                },
            )
            .map_err(|_| DictateError::Crypto("wrap failed".into()))?;
        Ok(WrappedKey {
            nonce,
            ciphertext: ct,
        })
    }

    pub fn unwrap_key(&self, w: &WrappedKey) -> Result<Key> {
        let cipher = XChaCha20Poly1305::new(self.0.as_ref().into());
        let mut pt = cipher
            .decrypt(
                XNonce::from_slice(&w.nonce),
                Payload {
                    msg: &w.ciphertext,
                    aad: b"dictate wrap v1",
                },
            )
            .map_err(|_| DictateError::Crypto("unwrap failed: wrong key or corrupted".into()))?;
        if pt.len() != 32 {
            pt.zeroize();
            return Err(DictateError::Crypto("bad wrapped key length".into()));
        }
        let mut k = [0u8; 32];
        k.copy_from_slice(&pt);
        pt.zeroize();
        Ok(Key(k))
    }

    /// Seal a small blob (transcript, notes) with a random nonce.
    /// Output: nonce(24) || ciphertext+tag.
    pub fn seal_blob(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new(self.0.as_ref().into());
        let mut nonce = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| DictateError::Crypto("seal failed".into()))?;
        let mut out = Vec::with_capacity(24 + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open_blob(&self, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 24 + 16 {
            return Err(DictateError::Crypto("sealed blob too short".into()));
        }
        let cipher = XChaCha20Poly1305::new(self.0.as_ref().into());
        cipher
            .decrypt(
                XNonce::from_slice(&sealed[..24]),
                Payload {
                    msg: &sealed[24..],
                    aad,
                },
            )
            .map_err(|_| DictateError::Crypto("blob authentication failed".into()))
    }

    /// Derive a key from a passphrase with Argon2id (m=64 MiB, t=3, p=1).
    pub fn from_passphrase(passphrase: &str, salt: &[u8; 16]) -> Result<Key> {
        use argon2::{Algorithm, Argon2, Params, Version};
        let params = Params::new(64 * 1024, 3, 1, Some(32))
            .map_err(|e| DictateError::Crypto(e.to_string()))?;
        let mut out = [0u8; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .map_err(|e| DictateError::Crypto(e.to_string()))?;
        Ok(Key(out))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

impl WrappedKey {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = self.nonce.to_vec();
        v.extend_from_slice(&self.ciphertext);
        v
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        if b.len() != 24 + 32 + 16 {
            return Err(DictateError::Crypto("bad wrapped key".into()));
        }
        let mut nonce = [0u8; 24];
        nonce.copy_from_slice(&b[..24]);
        Ok(Self {
            nonce,
            ciphertext: b[24..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_roundtrip_and_wrong_key() -> Result<()> {
        let master = Key::generate();
        let data = Key::generate();
        let w = master.wrap(&data)?;
        let w2 = WrappedKey::from_bytes(&w.to_bytes())?;
        assert_eq!(master.unwrap_key(&w2)?, data);
        assert!(Key::generate().unwrap_key(&w2).is_err());
        Ok(())
    }

    #[test]
    fn blob_roundtrip_and_tamper() -> Result<()> {
        let k = Key::generate();
        let mut s = k.seal_blob(b"hello", b"aad")?;
        assert_eq!(k.open_blob(&s, b"aad")?, b"hello");
        assert!(k.open_blob(&s, b"other").is_err());
        let last = s.len() - 1;
        s[last] ^= 1;
        assert!(k.open_blob(&s, b"aad").is_err());
        Ok(())
    }

    #[test]
    fn passphrase_is_deterministic() -> Result<()> {
        let salt = [7u8; 16];
        assert_eq!(
            Key::from_passphrase("pw", &salt)?,
            Key::from_passphrase("pw", &salt)?
        );
        assert_ne!(
            Key::from_passphrase("pw", &salt)?,
            Key::from_passphrase("pw2", &salt)?
        );
        Ok(())
    }
}
