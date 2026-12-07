//! Live captions (SPEC §5.1 live path): streaming endpointing over an
//! offline engine. Audio is buffered per utterance; a partial caption is
//! decoded every `partial_every_ms` while speech continues, and the utterance
//! is finalised after `endpoint_silence_ms` of silence or `max_utterance_ms`.
//! Runs on its own thread; if it falls behind, the caller drops frames
//! (captions degrade, the spool never does).

use crate::{AsrEngine, DecodeOptions};
use dictate_core::{Result, Word};

#[derive(Debug, Clone, PartialEq)]
pub enum Caption {
    /// Provisional text for the utterance in progress.
    Partial { start_ms: u64, text: String },
    /// Final words for a completed utterance.
    Final { words: Vec<Word> },
}

pub struct LiveConfig {
    pub frame: usize,
    pub threshold_db: f32,
    pub endpoint_silence_ms: u64,
    pub max_utterance_ms: u64,
    pub partial_every_ms: u64,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            frame: 480,
            // Low enough for a quiet, far-away speaker; the adaptive noise
            // floor (+9 dB) keeps steady room noise out.
            threshold_db: -62.0,
            endpoint_silence_ms: 600,
            max_utterance_ms: 15_000,
            partial_every_ms: 1_000,
        }
    }
}

/// A quiet utterance brought up to about -20 dBFS (at most +30 dB, peaks
/// limited), so a far-away speaker decodes as well as a near one.
fn leveled(utt: &[f32]) -> std::borrow::Cow<'_, [f32]> {
    let e = utt.iter().map(|s| s * s).sum::<f32>() / utt.len().max(1) as f32;
    let db = 10.0 * e.max(1e-12).log10();
    let gain_db = (-20.0 - db).clamp(0.0, 30.0);
    if gain_db < 1.0 {
        return std::borrow::Cow::Borrowed(utt);
    }
    let g = 10f32.powf(gain_db / 20.0);
    std::borrow::Cow::Owned(
        utt.iter()
            .map(|s| {
                let x = s * g;
                if x.abs() <= 0.9 {
                    x
                } else {
                    x.signum() * (0.9 + 0.1 * ((x.abs() - 0.9) / 0.1).tanh())
                }
            })
            .collect(),
    )
}

pub struct LiveTranscriber {
    cfg: LiveConfig,
    opts: DecodeOptions,
    pending: Vec<f32>,
    utt: Vec<f32>,
    utt_start_ms: u64,
    in_speech: bool,
    silence_ms: u64,
    since_partial_ms: u64,
    /// Timeline position (ms) of the next sample.
    pos_ms: u64,
    /// Adaptive noise floor (dB).
    floor_db: f32,
}

impl LiveTranscriber {
    pub fn new(cfg: LiveConfig, opts: DecodeOptions) -> Self {
        Self {
            cfg,
            opts,
            pending: Vec::new(),
            utt: Vec::new(),
            utt_start_ms: 0,
            in_speech: false,
            silence_ms: 0,
            since_partial_ms: 0,
            pos_ms: 0,
            floor_db: -60.0,
        }
    }

    /// Jump the timeline (after a pause) without feeding audio.
    pub fn skip_ms(&mut self, ms: u64) {
        self.pos_ms += ms;
    }

    /// Feed 16 kHz mono audio; returns any captions produced.
    pub fn push(&mut self, engine: &mut dyn AsrEngine, pcm: &[f32]) -> Result<Vec<Caption>> {
        self.pending.extend_from_slice(pcm);
        let mut out = Vec::new();
        let frame_ms = (self.cfg.frame as u64 * 1000) / 16_000;
        while self.pending.len() >= self.cfg.frame {
            let f: Vec<f32> = self.pending.drain(..self.cfg.frame).collect();
            let e = f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32;
            let db = 10.0 * e.max(1e-10).log10();
            let speech = db > self.cfg.threshold_db.max(self.floor_db + 9.0);
            if !speech {
                self.floor_db = 0.98 * self.floor_db + 0.02 * db;
            }
            if speech && !self.in_speech {
                self.in_speech = true;
                self.utt_start_ms = self.pos_ms.saturating_sub(200);
                self.silence_ms = 0;
                self.since_partial_ms = 0;
            }
            if self.in_speech {
                self.utt.extend_from_slice(&f);
                self.since_partial_ms += frame_ms;
                self.silence_ms = if speech {
                    0
                } else {
                    self.silence_ms + frame_ms
                };
                let len_ms = (self.utt.len() as u64 * 1000) / 16_000;
                if self.silence_ms >= self.cfg.endpoint_silence_ms
                    || len_ms >= self.cfg.max_utterance_ms
                {
                    let words =
                        engine.transcribe(&leveled(&self.utt), self.utt_start_ms, &self.opts)?;
                    let words = crate::guards::apply(words, &[]);
                    if !words.is_empty() {
                        out.push(Caption::Final { words });
                    }
                    self.utt.clear();
                    self.in_speech = false;
                } else if self.since_partial_ms >= self.cfg.partial_every_ms {
                    self.since_partial_ms = 0;
                    let words =
                        engine.transcribe(&leveled(&self.utt), self.utt_start_ms, &self.opts)?;
                    let text = words
                        .iter()
                        .map(|w| w.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !text.is_empty() {
                        out.push(Caption::Partial {
                            start_ms: self.utt_start_ms,
                            text,
                        });
                    }
                }
            }
            self.pos_ms += frame_ms;
        }
        Ok(out)
    }

    /// Finalise any utterance in progress (on stop/pause).
    pub fn flush(&mut self, engine: &mut dyn AsrEngine) -> Result<Vec<Caption>> {
        let mut out = Vec::new();
        if !self.utt.is_empty() {
            let words = engine.transcribe(&leveled(&self.utt), self.utt_start_ms, &self.opts)?;
            let words = crate::guards::apply(words, &[]);
            if !words.is_empty() {
                out.push(Caption::Final { words });
            }
            self.utt.clear();
            self.in_speech = false;
            self.silence_ms = 0;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::ScriptedEngine;

    #[test]
    fn partials_then_final_on_silence() -> Result<()> {
        let mut eng = ScriptedEngine::words_per_second(3.0);
        let mut lt = LiveTranscriber::new(LiveConfig::default(), DecodeOptions::default());
        let mut caps = Vec::new();
        let speech: Vec<f32> = (0..16_000 * 3)
            .map(|i| (i as f32 * 0.07).sin() * 0.3)
            .collect();
        caps.extend(lt.push(&mut eng, &vec![0.0005; 8_000])?);
        for chunk in speech.chunks(1_600) {
            caps.extend(lt.push(&mut eng, chunk)?);
        }
        caps.extend(lt.push(&mut eng, &vec![0.0005; 16_000])?);
        assert!(caps.iter().any(|c| matches!(c, Caption::Partial { .. })));
        let finals: Vec<_> = caps
            .iter()
            .filter_map(|c| {
                if let Caption::Final { words } = c {
                    Some(words)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(finals.len(), 1);
        assert!(
            finals[0][0].start_ms >= 250 && finals[0][0].start_ms <= 600,
            "{}",
            finals[0][0].start_ms
        );
        Ok(())
    }

    #[test]
    fn weak_far_speech_is_still_captioned() -> Result<()> {
        // About -51 dBFS speech in a quiet (-86 dBFS) room: below the old
        // fixed -42 dB threshold, well above this room's noise floor.
        let mut eng = ScriptedEngine::words_per_second(3.0);
        let mut lt = LiveTranscriber::new(LiveConfig::default(), DecodeOptions::default());
        let mut caps = lt.push(&mut eng, &vec![0.00005; 16_000])?;
        let speech: Vec<f32> = (0..16_000 * 3)
            .map(|i| (i as f32 * 0.07).sin() * 0.004)
            .collect();
        for chunk in speech.chunks(1_600) {
            caps.extend(lt.push(&mut eng, chunk)?);
        }
        caps.extend(lt.push(&mut eng, &vec![0.00005; 16_000])?);
        assert!(caps.iter().any(|c| matches!(c, Caption::Final { .. })));
        Ok(())
    }

    #[test]
    fn quiet_utterances_are_leveled() {
        let quiet = vec![0.001f32; 1_000];
        let l = leveled(&quiet);
        // -60 dBFS: raised by the full 30 dB, not all the way to -20.
        assert!((l[0] - 0.0316).abs() < 0.001, "{}", l[0]);
        let mid = leveled(&[0.01f32; 1_000]);
        assert!((mid[0] - 0.1).abs() < 0.001, "{}", mid[0]);
        let loud = vec![0.2f32; 10];
        assert!(matches!(leveled(&loud), std::borrow::Cow::Borrowed(_)));
    }
}
