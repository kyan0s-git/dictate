//! Core domain model for Dictate (see `docs/SPEC.md` §3).
//!
//! This crate has no I/O. It defines the shared vocabulary used by every other
//! crate: identifiers, the session state machine, transcript types, error codes
//! and hardware tiers.

pub mod error;
pub mod hardware;
pub mod session;
pub mod transcript;

pub use error::{DictateError, ErrorCode, Result};
pub use hardware::{HardwareProfile, Profile, Tier};
pub use session::{SessionId, SessionSource, SessionState, Transition};
pub use transcript::{Segment, SpeakerId, SpeakerRoles, TranscriptDoc, TranscriptKind, Word};
