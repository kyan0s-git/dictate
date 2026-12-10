//! Worker IPC: length-prefixed (u32 LE) JSON messages over the worker's
//! stdin/stdout pipes. Secrets (the master key) are sent only over the pipe,
//! never in argv or environment variables.

use dictate_core::{DictateError, Result, SessionId, Tier};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{Read, Write};

/// 2: stage-boundary handshake (`Boundary` / `Continue`), low-power hello.
/// 3: `Pause` / `Resume` at any time, answered by `Paused` / `Resumed`.
pub const PROTOCOL_VERSION: u32 = 3;
const MAX_MSG: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol: u32,
        data_dir: String,
        master_key_hex: String,
        tier: Tier,
        threads: usize,
        demo_mode: bool,
        /// Low-power profile: the smaller notes model, half the threads.
        #[serde(default)]
        low_power: bool,
    },
    Finalize {
        session_id: SessionId,
    },
    /// Answer to [`Event::Boundary`]: `go: false` stops the job there.
    Continue {
        go: bool,
    },
    /// Pause the running job at its next pause point (several a second
    /// while transcribing) and hold it there, models loaded, until
    /// [`Request::Resume`]. Sent at any time, also between jobs: a job that
    /// starts while paused waits before its first stage.
    Pause,
    Resume,
    Ping,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Ready {
        protocol: u32,
    },
    Progress {
        session_id: SessionId,
        stage: String,
        done: usize,
        total: usize,
    },
    StageDone {
        session_id: SessionId,
        stage: String,
        skipped: bool,
        note: Option<String>,
    },
    /// The next stage is about to start; the worker waits for a
    /// [`Request::Continue`].
    Boundary {
        session_id: SessionId,
        next: String,
    },
    Finished {
        session_id: SessionId,
        ok: bool,
        error_code: Option<String>,
        /// Stopped at a stage boundary on request; not an error.
        #[serde(default)]
        yielded: bool,
    },
    /// The job is held at a pause point (answer to [`Request::Pause`]).
    Paused {
        session_id: SessionId,
    },
    /// The job carries on after [`Request::Resume`].
    Resumed {
        session_id: SessionId,
    },
    Pong,
    Error {
        code: String,
        message: String,
    },
}

pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<()> {
    let body = serde_json::to_vec(msg).map_err(|e| DictateError::Internal(e.to_string()))?;
    let len = u32::try_from(body.len())
        .map_err(|_| DictateError::Internal("message too large".into()))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()?;
    Ok(())
}

/// Returns Ok(None) on clean EOF.
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<Option<T>> {
    let mut lb = [0u8; 4];
    match r.read_exact(&mut lb) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(lb);
    if len > MAX_MSG {
        return Err(DictateError::Internal("IPC message too large".into()));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| DictateError::Internal(format!("IPC decode: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() -> Result<()> {
        let mut buf = Vec::new();
        let m = Request::Finalize {
            session_id: SessionId::new(),
        };
        write_msg(&mut buf, &m)?;
        write_msg(&mut buf, &Request::Ping)?;
        let mut r = &buf[..];
        assert_eq!(read_msg::<_, Request>(&mut r)?, Some(m));
        assert_eq!(read_msg::<_, Request>(&mut r)?, Some(Request::Ping));
        assert_eq!(read_msg::<_, Request>(&mut r)?, None);
        Ok(())
    }
}
