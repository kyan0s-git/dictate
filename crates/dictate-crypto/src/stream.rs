//! Chunked AEAD stream in the STREAM construction (Hoang, Reyhanitabar,
//! Rogaway, Vizár 2015): nonce = prefix(19) || counter(4, BE) || last_flag(1).
//! Reordering, duplication and truncation are all detected: a stream that
//! does not end with a chunk flagged `last` is reported as truncated, which
//! the spool recovery treats as "crash during recording".

use crate::keys::Key;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use dictate_core::{DictateError, Result};
use rand::RngCore;

pub const NONCE_PREFIX_LEN: usize = 19;
pub const TAG_LEN: usize = 16;

fn nonce(prefix: &[u8; NONCE_PREFIX_LEN], counter: u32, last: bool) -> XNonce {
    let mut n = [0u8; 24];
    n[..NONCE_PREFIX_LEN].copy_from_slice(prefix);
    n[NONCE_PREFIX_LEN..NONCE_PREFIX_LEN + 4].copy_from_slice(&counter.to_be_bytes());
    n[23] = u8::from(last);
    *XNonce::from_slice(&n)
}

pub struct StreamSealer {
    cipher: XChaCha20Poly1305,
    prefix: [u8; NONCE_PREFIX_LEN],
    counter: u32,
    finished: bool,
}

impl StreamSealer {
    pub fn new(key: &Key) -> Self {
        let mut prefix = [0u8; NONCE_PREFIX_LEN];
        rand::rngs::OsRng.fill_bytes(&mut prefix);
        Self::with_prefix(key, prefix, 0)
    }

    /// Resume sealing an existing stream (after recovery) at `counter`.
    pub fn with_prefix(key: &Key, prefix: [u8; NONCE_PREFIX_LEN], counter: u32) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.as_bytes().into()),
            prefix,
            counter,
            finished: false,
        }
    }

    pub fn prefix(&self) -> [u8; NONCE_PREFIX_LEN] {
        self.prefix
    }

    pub fn counter(&self) -> u32 {
        self.counter
    }

    /// Seal one chunk. `aad` binds chunk metadata (e.g. sequence, timestamp).
    pub fn seal(&mut self, plaintext: &[u8], aad: &[u8], last: bool) -> Result<Vec<u8>> {
        if self.finished {
            return Err(DictateError::Crypto("stream already finished".into()));
        }
        if self.counter == u32::MAX {
            return Err(DictateError::Crypto("stream counter exhausted".into()));
        }
        let n = nonce(&self.prefix, self.counter, last);
        let ct = self
            .cipher
            .encrypt(
                &n,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| DictateError::Crypto("seal failed".into()))?;
        self.counter += 1;
        self.finished = last;
        Ok(ct)
    }
}

pub struct StreamOpener {
    cipher: XChaCha20Poly1305,
    prefix: [u8; NONCE_PREFIX_LEN],
    counter: u32,
    finished: bool,
}

/// Result of opening one chunk.
#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
    pub plaintext: Vec<u8>,
    pub last: bool,
}

impl StreamOpener {
    pub fn new(key: &Key, prefix: [u8; NONCE_PREFIX_LEN]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.as_bytes().into()),
            prefix,
            counter: 0,
            finished: false,
        }
    }

    pub fn counter(&self) -> u32 {
        self.counter
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Skip a chunk that failed authentication (quarantine) so later chunks
    /// can still be opened.
    pub fn skip(&mut self) {
        self.counter = self.counter.saturating_add(1);
    }

    /// Open the next chunk; tries the "not last" nonce first, then "last".
    pub fn open(&mut self, ciphertext: &[u8], aad: &[u8]) -> Result<Opened> {
        if self.finished {
            return Err(DictateError::Crypto("data after final chunk".into()));
        }
        for last in [false, true] {
            let n = nonce(&self.prefix, self.counter, last);
            if let Ok(pt) = self.cipher.decrypt(
                &n,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            ) {
                self.counter += 1;
                self.finished = last;
                return Ok(Opened {
                    plaintext: pt,
                    last,
                });
            }
        }
        Err(DictateError::Crypto(format!(
            "chunk {} failed authentication",
            self.counter
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() -> Result<()> {
        let k = Key::generate();
        let mut s = StreamSealer::new(&k);
        let c0 = s.seal(b"a", b"0", false)?;
        let c1 = s.seal(b"b", b"1", true)?;
        let mut o = StreamOpener::new(&k, s.prefix());
        assert_eq!(o.open(&c0, b"0")?.plaintext, b"a");
        let r = o.open(&c1, b"1")?;
        assert!(r.last && o.is_finished());
        Ok(())
    }

    #[test]
    fn reorder_is_detected() -> Result<()> {
        let k = Key::generate();
        let mut s = StreamSealer::new(&k);
        let _c0 = s.seal(b"a", b"", false)?;
        let c1 = s.seal(b"b", b"", false)?;
        let mut o = StreamOpener::new(&k, s.prefix());
        assert!(o.open(&c1, b"").is_err());
        Ok(())
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_chunks_roundtrip(chunks in proptest::collection::vec(proptest::collection::vec(proptest::num::u8::ANY, 0..300), 1..8)) {
            let k = Key::generate();
            let mut s = StreamSealer::new(&k);
            let n = chunks.len();
            let sealed: Vec<_> = chunks.iter().enumerate().map(|(i, c)| s.seal(c, &[], i + 1 == n)).collect::<Result<_>>().map_err(|e| proptest::test_runner::TestCaseError::fail(e.to_string()))?;
            let mut o = StreamOpener::new(&k, s.prefix());
            for (c, orig) in sealed.iter().zip(&chunks) {
                let opened = o.open(c, &[]).map_err(|e| proptest::test_runner::TestCaseError::fail(e.to_string()))?;
                proptest::prop_assert_eq!(&opened.plaintext, orig);
            }
            proptest::prop_assert!(o.is_finished());
        }
    }
}
