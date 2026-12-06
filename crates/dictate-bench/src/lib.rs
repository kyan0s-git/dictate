//! Benchmark metrics (SPEC §13): word error rate, diarization error rate
//! (with overlap, no collar by default), and the first-run hardware probe
//! that picks a model tier.

pub mod der;
pub mod hardware;
pub mod wer;
