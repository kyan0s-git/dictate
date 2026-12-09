//! Audio for Dictate: capture (feature `capture`), DSP, the crash-safe
//! encrypted spool used while a session is in progress (SPEC §4.3) and Ogg
//! Opus warm storage (SPEC §7.2).

pub mod dsp;
pub mod enhance;
pub mod flac;
pub mod opus_store;
pub mod resample;
pub mod spool;

#[cfg(feature = "capture")]
pub mod capture;

/// Internal processing sample rate for every model in the pipeline.
pub const PIPELINE_RATE: u32 = 16_000;
