//! Application services behind the Dictate UI (SPEC §3.1 "app core").
//!
//! The Tauri shell is a thin command layer over this crate so the logic can
//! be tested without a webview:
//!
//! * [`service::Service`] — the open, encrypted library: launch recovery,
//!   retention sweeps, session detail, deletion (crypto-shred).
//! * [`masterkey`] — master-key custody (OS keychain or passphrase).
//! * [`recorder::Recorder`] — device-agnostic capture sink: DSP → 16 kHz →
//!   crash-safe spool, levels, live-caption fan-out, disk guard.
//! * [`live::LiveCaptions`] — live caption thread.
//! * [`import`] — decode audio/video files into a session.
//! * [`export`] — Markdown, plain text, SRT, WebVTT and JSON, with redaction.
//! * [`installer`] — resumable, hash-verified model downloads.
//! * [`power`] — battery or mains, and what the queue does on battery.
//! * [`queue::FinalizeQueue`] — serial finalisation through the supervised
//!   worker process.

pub mod export;
pub mod import;
pub mod installer;
pub mod live;
pub mod masterkey;
pub mod power;
pub mod queue;
pub mod recorder;
pub mod service;
pub mod sync;

#[cfg(feature = "capture")]
pub mod capture_loop;

pub use service::{Service, SessionDetail, SpeakerPriority};
