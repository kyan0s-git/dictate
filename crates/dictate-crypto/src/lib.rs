//! Cryptography for Dictate (SPEC §9.3).
//!
//! Key hierarchy:
//! ```text
//! OS keystore ── Master Key (optionally wrapped by Argon2id(passphrase))
//!                  ├── DB key (SQLCipher)
//!                  └── Session Data Key (random, per session, wrapped by Master Key)
//!                        └── AEAD streams for audio and transcript blobs
//! ```
//! Destroying a session data key crypto-shreds that session.
//!
//! Only RustCrypto primitives are used; nothing here is home-grown beyond
//! framing.

pub mod audit;
pub mod keys;
pub mod keystore;
pub mod stream;

pub use audit::{AuditChain, AuditRecord};
pub use keys::{Key, WrappedKey};
pub use keystore::{KeyStore, MemoryKeyStore};
pub use stream::{StreamOpener, StreamSealer, NONCE_PREFIX_LEN, TAG_LEN};
