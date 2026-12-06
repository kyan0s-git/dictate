//! Error taxonomy (SPEC §8.2). Every error carries a stable code that is safe
//! to log and show to the user; diagnostic detail never includes user content.

use serde::{Deserialize, Serialize};
use std::fmt;

pub type Result<T, E = DictateError> = std::result::Result<T, E>;

/// Stable, user-visible error code such as `E-STOR-003`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ErrorCode {
    pub domain: &'static str,
    pub number: u16,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "E-{}-{:03}", self.domain, self.number)
    }
}

macro_rules! code {
    ($d:literal, $n:literal) => {
        ErrorCode {
            domain: $d,
            number: $n,
        }
    };
}

#[derive(Debug, thiserror::Error)]
pub enum DictateError {
    /// Recoverable: switch device and keep recording.
    #[error("audio device error: {0}")]
    Device(String),
    /// Disk full, I/O failure or corruption.
    #[error("storage error: {0}")]
    Storage(String),
    #[error("disk is full")]
    DiskFull,
    /// Missing, corrupt or incompatible model.
    #[error("model error: {0}")]
    Model(String),
    /// OOM, NaN, timeout in inference.
    #[error("inference error: {0}")]
    Inference(String),
    /// Authentication tag mismatch or key problem. Never silently ignored.
    #[error("crypto error: {0}")]
    Crypto(String),
    /// Blocked by workspace / admin policy.
    #[error("blocked by policy: {0}")]
    Policy(String),
    #[error("update error: {0}")]
    Update(String),
    #[error("invalid state transition from {from:?} on {event:?}")]
    InvalidTransition {
        from: crate::SessionState,
        event: crate::Transition,
    },
    #[error("not found: {0}")]
    NotFound(String),
    /// Download or remote-service failure (only for opt-in network features).
    #[error("network error: {0}")]
    Network(String),
    #[error("cancelled")]
    Cancelled,
    #[error("internal error: {0}")]
    Internal(String),
}

impl DictateError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Device(_) => code!("DEV", 1),
            Self::Storage(_) => code!("STOR", 1),
            Self::DiskFull => code!("STOR", 2),
            Self::Model(_) => code!("MODEL", 1),
            Self::Inference(_) => code!("INF", 1),
            Self::Crypto(_) => code!("CRYPT", 1),
            Self::Policy(_) => code!("POL", 1),
            Self::Update(_) => code!("UPD", 1),
            Self::InvalidTransition { .. } => code!("STATE", 1),
            Self::NotFound(_) => code!("NF", 1),
            Self::Network(_) => code!("NET", 1),
            Self::Cancelled => code!("CANCEL", 1),
            Self::Internal(_) => code!("INT", 1),
        }
    }

    /// Short, user-facing suggestion. Contains no user content.
    pub fn user_action(&self) -> &'static str {
        match self {
            Self::Device(_) => "Check that your microphone is connected. Recording continues on the default device.",
            Self::Storage(_) => "Your existing recordings are safe. Free some disk space or check the drive, then retry.",
            Self::DiskFull => "The disk is full. The recording was stopped safely; free space to continue.",
            Self::Model(_) => "A model file is missing or damaged. Dictate will re-download it.",
            Self::Inference(_) => "Processing failed. Dictate will retry with a smaller model.",
            Self::Crypto(_) => "Some data failed an integrity check and was set aside. Other data is unaffected.",
            Self::Policy(_) => "This action is disabled by your organisation's policy.",
            Self::Update(_) => "The update could not be installed. You can keep using the current version.",
            Self::InvalidTransition { .. } | Self::Internal(_) => "Something unexpected happened. Please send a diagnostics bundle.",
            Self::NotFound(_) => "The item no longer exists.",
            Self::Network(_) => "Check your internet connection. Downloads resume where they stopped.",
            Self::Cancelled => "Cancelled.",
        }
    }

    /// Whether retrying the same operation may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Device(_) | Self::Inference(_) | Self::Update(_) | Self::Network(_)
        )
    }
}

impl From<std::io::Error> for DictateError {
    fn from(e: std::io::Error) -> Self {
        // ENOSPC = 28 on Linux/macOS, ERROR_DISK_FULL = 112 / ERROR_HANDLE_DISK_FULL = 39 on Windows.
        match e.raw_os_error() {
            Some(28) if cfg!(unix) => Self::DiskFull,
            Some(39 | 112) if cfg!(windows) => Self::DiskFull,
            _ => Self::Storage(e.kind().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_format_stably() {
        assert_eq!(DictateError::DiskFull.code().to_string(), "E-STOR-002");
        assert_eq!(
            DictateError::Model("x".into()).code().to_string(),
            "E-MODEL-001"
        );
    }
}
