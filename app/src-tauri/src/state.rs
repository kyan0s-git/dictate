//! Process-wide application state held by Tauri.

use dictate_core::{DictateError, HardwareProfile, Result, Tier};
use dictate_service::live::LiveCaptions;
use dictate_service::masterkey::KeySource;
use dictate_service::queue::FinalizeQueue;
use dictate_service::Service;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

#[cfg(feature = "capture")]
pub struct ActiveRecording {
    pub handle: dictate_service::capture_loop::RecordingHandle,
    pub live: Option<LiveCaptions>,
    pub live_model: String,
}

#[cfg(not(feature = "capture"))]
pub struct ActiveRecording {
    pub live: Option<LiveCaptions>,
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub svc: RwLock<Option<Arc<Service>>>,
    pub key_source: Mutex<Option<KeySource>>,
    pub queue: Mutex<Option<FinalizeQueue>>,
    pub recording: Mutex<Option<ActiveRecording>>,
    pub installs: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub profile: Mutex<Option<HardwareProfile>>,
}

/// Error shape sent to the UI: a stable code, a technical message for the
/// diagnostics view, and a user-facing action (SPEC §10.3).
#[derive(Debug, Serialize)]
pub struct UiError {
    pub code: String,
    pub message: String,
    pub action: String,
}

impl From<DictateError> for UiError {
    fn from(e: DictateError) -> Self {
        Self {
            code: e.code().to_string(),
            message: e.to_string(),
            action: e.user_action().to_string(),
        }
    }
}

pub type Cmd<T> = std::result::Result<T, UiError>;

pub fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock()
        .map_err(|_| DictateError::Internal("state lock poisoned".into()))
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            svc: RwLock::new(None),
            key_source: Mutex::new(None),
            queue: Mutex::new(None),
            recording: Mutex::new(None),
            installs: Mutex::new(HashMap::new()),
            profile: Mutex::new(None),
        }
    }

    pub fn svc(&self) -> Result<Arc<Service>> {
        self.svc
            .read()
            .map_err(|_| DictateError::Internal("state lock poisoned".into()))?
            .clone()
            .ok_or_else(|| DictateError::Crypto("library is locked".into()))
    }

    /// The probe (run once per launch) plus the final-pass speeds real jobs
    /// measured on this machine, which the worker stores in the library.
    pub fn profile(&self) -> Result<HardwareProfile> {
        let mut p = {
            let mut g = lock(&self.profile)?;
            match g.as_ref() {
                Some(p) => p.clone(),
                None => {
                    let p = dictate_bench::hardware::probe();
                    *g = Some(p.clone());
                    p
                }
            }
        };
        if let Ok(svc) = self.svc() {
            let store = svc.store()?;
            for t in [Tier::A, Tier::B, Tier::C] {
                let v = store
                    .setting(&dictate_core::hardware::final_rtf_setting(t))?
                    .and_then(|v| v.parse::<f32>().ok());
                if let Some(r) = v {
                    p.measured_final_rtf.push((t, r));
                }
            }
        }
        Ok(p)
    }

    /// Tier: user override (setting `tier`) or the probe's.
    pub fn tier(&self) -> Result<Tier> {
        if let Ok(svc) = self.svc() {
            match svc.store()?.setting("tier")?.as_deref() {
                Some("A") => return Ok(Tier::A),
                Some("B") => return Ok(Tier::B),
                Some("C") => return Ok(Tier::C),
                _ => {}
            }
        }
        Ok(self.profile()?.tier())
    }

    pub fn demo_mode(&self) -> bool {
        self.svc()
            .ok()
            .and_then(|s| {
                s.store()
                    .ok()
                    .and_then(|st| st.setting("demo_mode").ok().flatten())
            })
            .as_deref()
            == Some("true")
    }

    /// The worker binary ships next to the app executable (Tauri sidecar);
    /// in development it is in the same cargo target directory.
    pub fn worker_exe() -> Result<PathBuf> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .ok_or_else(|| DictateError::Internal("no exe dir".into()))?;
        Ok(dir.join(format!("dictate-worker{}", std::env::consts::EXE_SUFFIX)))
    }
}
