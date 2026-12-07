//! Deterministic engine for tests and the UI's demo mode (no models needed).

use crate::{AsrEngine, DecodeOptions};
use dictate_core::{DictateError, Result, Word};

pub struct ScriptedEngine {
    pub words_per_s: f32,
    pub vocabulary: Vec<String>,
    pub fail_when_longer_than_s: Option<f32>,
    /// Return no words for audio longer than this (as a recogniser can for
    /// a long stretch of overlapping voices).
    pub silent_when_longer_than_s: Option<f32>,
    /// Reported by `prefers_single_speaker_chunks`.
    pub single_speaker: bool,
    pub calls: usize,
    counter: usize,
}

impl ScriptedEngine {
    pub fn words_per_second(words_per_s: f32) -> Self {
        let vocabulary = "today we will review the main ideas from last week and agree on the next steps for the project"
            .split(' ')
            .map(String::from)
            .collect();
        Self {
            words_per_s,
            vocabulary,
            fail_when_longer_than_s: None,
            silent_when_longer_than_s: None,
            single_speaker: false,
            calls: 0,
            counter: 0,
        }
    }
}

impl AsrEngine for ScriptedEngine {
    fn id(&self) -> &str {
        "scripted"
    }

    fn max_chunk_secs(&self) -> f32 {
        4.0
    }

    fn prefers_single_speaker_chunks(&self) -> bool {
        self.single_speaker
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        offset_ms: u64,
        _opts: &DecodeOptions,
    ) -> Result<Vec<Word>> {
        self.calls += 1;
        let dur = pcm.len() as f32 / 16_000.0;
        if self.fail_when_longer_than_s.is_some_and(|m| dur > m) {
            return Err(DictateError::Inference("simulated out-of-memory".into()));
        }
        if self.silent_when_longer_than_s.is_some_and(|m| dur > m) {
            return Ok(Vec::new());
        }
        let n = (dur * self.words_per_s).floor() as usize;
        let step = if n > 0 {
            (dur * 1000.0) as u64 / n as u64
        } else {
            0
        };
        Ok((0..n)
            .map(|i| {
                let text = self.vocabulary[self.counter % self.vocabulary.len()].clone();
                self.counter += 1;
                Word::new(
                    text,
                    offset_ms + i as u64 * step,
                    offset_ms + (i as u64 + 1) * step,
                    0.8,
                )
            })
            .collect())
    }
}
