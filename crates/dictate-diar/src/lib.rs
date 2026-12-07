//! Voice activity detection and speaker diarization (SPEC §5.2, §5.5).
//!
//! Pure-Rust pieces (always available, fully tested): energy VAD, cosine
//! agglomerative clustering, online centroid diarizer, channel-aware
//! labelling, correction propagation. ONNX-backed pieces (Silero VAD,
//! pyannote segmentation + speaker embeddings, GTCRN/DeepFilterNet-style
//! denoising) live behind the `sherpa` feature.

pub mod channel;
pub mod cluster;
pub mod online;
pub mod recluster;
pub mod vad;

#[cfg(feature = "sherpa")]
pub mod sherpa;

pub use dictate_align::SpeakerTurn;
use dictate_core::Result;

/// Options shared by diarizers.
#[derive(Debug, Clone, Copy)]
pub struct DiarizeOptions {
    /// Known number of speakers (user override), else estimated.
    pub num_speakers: Option<usize>,
    /// Cosine-distance threshold for merging clusters when estimating.
    pub threshold: f32,
    pub min_duration_on_s: f32,
    pub min_duration_off_s: f32,
    /// Keep overlapping first-pass turns apart when re-clustering (see
    /// `recluster::keep_overlaps`). Only worth it when overlapped speech is
    /// transcribed separately: on the eval sets it raised DER on two of
    /// three noisy cases.
    pub keep_overlaps: bool,
}

impl Default for DiarizeOptions {
    fn default() -> Self {
        Self {
            num_speakers: None,
            threshold: 0.5,
            min_duration_on_s: 0.3,
            min_duration_off_s: 0.5,
            keep_overlaps: false,
        }
    }
}

/// Offline diarizer over 16 kHz mono audio. Returned turns may overlap.
pub trait Diarizer: Send {
    fn id(&self) -> &str;
    fn diarize(&mut self, pcm: &[f32], opts: &DiarizeOptions) -> Result<Vec<SpeakerTurn>>;
    /// The speaker-embedding model the diarizer uses, if it exposes one
    /// (for checks after diarization, such as finding classmates inside a
    /// teacher's turns).
    fn embedder(&mut self) -> Option<&mut dyn Embedder> {
        None
    }
}

/// Speaker embedding extractor (used by clustering, online diarization and
/// opt-in voiceprints).
pub trait Embedder: Send {
    fn dim(&self) -> usize;
    fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>>;
}

/// Speech enhancement (SPEC §5.3): used for embeddings, and for ASR only when
/// an A/B check says it helps.
pub trait Denoiser: Send {
    fn denoise(&mut self, pcm: &[f32]) -> Result<Vec<f32>>;
}

/// Target-speaker extraction: keep one person's voice where several talk
/// at once, so each overlapping speaker can be transcribed separately.
pub trait VoiceExtractor: Send {
    /// `sample` is at least [`VOICE_SAMPLE_MS`] of the target speaker alone
    /// (16 kHz). Returns `audio` with only that voice, sample for sample.
    fn extract(&mut self, sample: &[f32], audio: &[f32]) -> Result<Vec<f32>>;
}

/// Shortest voice sample a [`VoiceExtractor`] needs.
pub const VOICE_SAMPLE_MS: u64 = 3_000;
