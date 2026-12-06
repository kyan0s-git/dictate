//! Session lifecycle state machine (SPEC §3.3).

use crate::error::{DictateError, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    /// Time-ordered (UUIDv7) so sessions sort by creation in indexes.
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for SessionId {
    type Err = DictateError;
    fn from_str(s: &str) -> Result<Self> {
        Uuid::parse_str(s)
            .map(Self)
            .map_err(|_| DictateError::NotFound("session id".into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    Mic,
    System,
    Both,
    Import,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Recording,
    Paused,
    Finalizing,
    Ready,
    NeedsAttention,
    Recovering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    Start,
    Pause,
    Resume,
    Stop,
    /// File import skips recording and goes straight to finalisation.
    Import,
    JobsSucceeded,
    JobsFailed,
    Retry,
    /// Detected on launch for any session that was not Idle/Ready.
    CrashDetected,
    RecoveryComplete,
    Rerun,
}

impl SessionState {
    /// Pure transition function. Every transition is journalled by the store
    /// *before* it takes effect (write-ahead).
    pub fn apply(self, event: Transition) -> Result<SessionState> {
        use SessionState as S;
        use Transition as T;
        let next = match (self, event) {
            (S::Idle, T::Start) => S::Recording,
            (S::Idle, T::Import) => S::Finalizing,
            (S::Recording, T::Pause) => S::Paused,
            (S::Paused, T::Resume) => S::Recording,
            (S::Recording | S::Paused, T::Stop) => S::Finalizing,
            (S::Finalizing, T::JobsSucceeded) => S::Ready,
            (S::Finalizing, T::JobsFailed) => S::NeedsAttention,
            (S::NeedsAttention, T::Retry) => S::Finalizing,
            (S::Ready, T::Rerun) => S::Finalizing,
            (S::Recording | S::Paused | S::Finalizing | S::Recovering, T::CrashDetected) => {
                S::Recovering
            }
            (S::Recovering, T::RecoveryComplete) => S::Finalizing,
            (from, event) => return Err(DictateError::InvalidTransition { from, event }),
        };
        Ok(next)
    }

    /// States a session must not be left in across an app restart.
    pub fn needs_recovery(self) -> bool {
        matches!(
            self,
            Self::Recording | Self::Paused | Self::Finalizing | Self::Recovering
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Ready => "ready",
            Self::NeedsAttention => "needs_attention",
            Self::Recovering => "recovering",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "idle" => Self::Idle,
            "recording" => Self::Recording,
            "paused" => Self::Paused,
            "finalizing" => Self::Finalizing,
            "ready" => Self::Ready,
            "needs_attention" => Self::NeedsAttention,
            "recovering" => Self::Recovering,
            other => return Err(DictateError::Internal(format!("unknown state {other}"))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState as S;
    use Transition as T;

    #[test]
    fn happy_path() -> Result<()> {
        let s = S::Idle
            .apply(T::Start)?
            .apply(T::Pause)?
            .apply(T::Resume)?
            .apply(T::Stop)?;
        assert_eq!(s, S::Finalizing);
        assert_eq!(s.apply(T::JobsSucceeded)?, S::Ready);
        Ok(())
    }

    #[test]
    fn crash_recovery_path() -> Result<()> {
        let s = S::Recording.apply(T::CrashDetected)?;
        assert_eq!(s, S::Recovering);
        assert_eq!(s.apply(T::RecoveryComplete)?, S::Finalizing);
        Ok(())
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        assert!(S::Ready.apply(T::Pause).is_err());
        assert!(S::Idle.apply(T::Stop).is_err());
    }

    #[test]
    fn state_strings_roundtrip() -> Result<()> {
        for s in [
            S::Idle,
            S::Recording,
            S::Paused,
            S::Finalizing,
            S::Ready,
            S::NeedsAttention,
            S::Recovering,
        ] {
            assert_eq!(S::parse(s.as_str())?, s);
        }
        Ok(())
    }
}
