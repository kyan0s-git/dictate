//! Speech recognition (SPEC §5.4).
//!
//! * [`AsrEngine`] abstracts a model; backends: sherpa-onnx (Moonshine,
//!   Parakeet TDT, Whisper, NeMo CTC, Qwen3-ASR) behind feature `sherpa`, and
//!   [`mock::ScriptedEngine`] for tests and demo mode.
//! * [`longform::transcribe_long`] chunks long audio at VAD pauses, retries
//!   failed chunks smaller, records gaps instead of failing the whole session
//!   and reports checkpoints so a crashed job resumes where it stopped.
//! * [`guards`], [`vocab`] and [`confidence`] implement hallucination
//!   filtering, custom-vocabulary correction, live/final agreement confidence
//!   and ROVER merging for accuracy mode.

pub mod ane;
pub mod confidence;
pub mod guards;
pub mod live;
pub mod longform;
pub mod mock;
pub mod tokens;
pub mod vocab;

#[cfg(feature = "sherpa")]
pub mod sherpa;

use dictate_core::{Result, Word};

#[derive(Debug, Clone, Default)]
pub struct DecodeOptions {
    /// ISO 639-1 code, or None for auto-detect.
    pub language: Option<String>,
    /// Custom vocabulary / hotwords (SPEC §5.4).
    pub hotwords: Vec<String>,
}

pub trait AsrEngine: Send {
    fn id(&self) -> &str;
    /// Largest chunk (seconds) this model handles well.
    fn max_chunk_secs(&self) -> f32 {
        30.0
    }
    /// Whether the model reports per-token times. Without them, words are
    /// spread over the chunk and long-form decoding re-maps them onto the
    /// chunk's speech so they do not land in pauses.
    fn has_word_timestamps(&self) -> bool {
        true
    }
    /// Whether chunks should hold one speaker. Transducers such as Parakeet
    /// can skip a whole utterance when a chunk spans a speaker change; other
    /// models lose more from the shorter context than they gain.
    fn prefers_single_speaker_chunks(&self) -> bool {
        false
    }
    /// Transcribe 16 kHz mono audio. Word times are absolute: `offset_ms` is
    /// added to model-relative times.
    fn transcribe(
        &mut self,
        pcm: &[f32],
        offset_ms: u64,
        opts: &DecodeOptions,
    ) -> Result<Vec<Word>>;
}
