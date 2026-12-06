//! Encrypted local store (SPEC §7).
//!
//! * SQLCipher database in WAL mode; the DB key is derived from the master key.
//! * Transcript and note blobs are additionally sealed with a per-session data
//!   key, so [`Store::delete_session`] crypto-shreds them.
//! * State transitions are journalled to `session_event` in the same
//!   transaction that changes `session.state` (write-ahead, SPEC §3.3).

mod blobs;
mod store;

pub use store::*;
