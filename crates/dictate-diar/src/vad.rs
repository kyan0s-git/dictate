//! Voice activity detection. [`EnergyVad`] is the dependency-free fallback;
//! Silero VAD (feature `sherpa`) is the default when its model is installed.

use dictate_core::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechSpan {
    pub start: usize,
    pub end: usize,
}

pub trait Vad: Send {
    /// Speech spans (sample indices) in a 16 kHz mono buffer.
    fn detect(&mut self, pcm: &[f32]) -> Result<Vec<SpeechSpan>>;
}

/// Adaptive energy VAD with hangover. Robust enough for gating and tests;
/// not a substitute for a neural VAD in noise.
#[derive(Debug, Clone)]
pub struct EnergyVad {
    pub frame: usize,
    /// dB above the estimated noise floor that counts as speech.
    pub margin_db: f32,
    pub min_speech_frames: usize,
    pub hangover_frames: usize,
}

impl Default for EnergyVad {
    fn default() -> Self {
        // 30 ms frames at 16 kHz.
        Self {
            frame: 480,
            margin_db: 9.0,
            min_speech_frames: 5,
            hangover_frames: 10,
        }
    }
}

fn frame_db(f: &[f32]) -> f32 {
    let e = f.iter().map(|s| s * s).sum::<f32>() / f.len().max(1) as f32;
    10.0 * e.max(1e-10).log10()
}

impl Vad for EnergyVad {
    fn detect(&mut self, pcm: &[f32]) -> Result<Vec<SpeechSpan>> {
        let dbs: Vec<f32> = pcm.chunks(self.frame).map(frame_db).collect();
        if dbs.is_empty() {
            return Ok(Vec::new());
        }
        // Noise floor: 10th percentile of frame energies.
        let mut sorted = dbs.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let floor = sorted[sorted.len() / 10].max(-70.0);
        let thr = floor + self.margin_db;
        let mut spans = Vec::new();
        let mut start: Option<usize> = None;
        let mut quiet = 0usize;
        for (i, &d) in dbs.iter().enumerate() {
            if d > thr {
                quiet = 0;
                start.get_or_insert(i);
            } else if let Some(s) = start {
                quiet += 1;
                if quiet > self.hangover_frames {
                    let end = i + 1 - quiet;
                    if end - s >= self.min_speech_frames {
                        spans.push(SpeechSpan {
                            start: s * self.frame,
                            end: (end * self.frame).min(pcm.len()),
                        });
                    }
                    start = None;
                    quiet = 0;
                }
            }
        }
        if let Some(s) = start {
            let end = dbs.len() - quiet;
            if end - s >= self.min_speech_frames {
                spans.push(SpeechSpan {
                    start: s * self.frame,
                    end: (end * self.frame).min(pcm.len()),
                });
            }
        }
        Ok(spans)
    }
}

/// Turn speech spans into ASR chunks of at most `max_len` samples, with
/// `pad` samples of context on each side.
///
/// With `merge` set, neighbouring spans separated by a short pause are
/// merged (cutting only at pauses), which gives timestamped models more
/// context. Without it every span is its own chunk, and when two padded
/// spans would overlap they are cut at the middle of the pause, so no audio
/// is decoded twice.
///
/// `barriers` (sorted sample positions, e.g. speaker changes) are never
/// crossed: spans are split at them, chunks are not merged across them and
/// padding stops at them.
pub fn chunk_spans(
    spans: &[SpeechSpan],
    total: usize,
    max_len: usize,
    pad: usize,
    merge: bool,
    barriers: &[usize],
) -> Vec<SpeechSpan> {
    let mut pieces: Vec<SpeechSpan> = Vec::new();
    for sp in spans {
        let mut s = sp.start;
        let first = barriers.partition_point(|&b| b <= s);
        for &b in barriers[first..].iter().take_while(|&&b| b < sp.end) {
            pieces.push(SpeechSpan { start: s, end: b });
            s = b;
        }
        pieces.push(SpeechSpan {
            start: s,
            end: sp.end,
        });
    }

    let mut out: Vec<SpeechSpan> = Vec::new();
    let mut prev_end: Option<usize> = None;
    for sp in &pieces {
        let i = barriers.partition_point(|&b| b <= sp.start);
        let lo = if i > 0 { barriers[i - 1] } else { 0 };
        let hi = barriers[barriers.partition_point(|&b| b < sp.end)..]
            .first()
            .copied()
            .unwrap_or(total)
            .min(total);
        let mut s = sp.start.saturating_sub(pad).max(lo);
        let e = (sp.end + pad).min(hi);
        if let (Some(last), Some(pe)) = (out.last_mut(), prev_end) {
            let blocked = barriers[barriers.partition_point(|&b| b < pe)..]
                .first()
                .is_some_and(|&b| b <= sp.start);
            if merge && !blocked && e - last.start <= max_len && s <= last.end + pad * 4 {
                last.end = e;
                prev_end = Some(sp.end);
                continue;
            }
            if s < last.end {
                let mid = pe + sp.start.saturating_sub(pe) / 2;
                last.end = last.end.min(mid.max(last.start + 1));
                s = s.max(last.end);
            }
        }
        // Split over-long single spans.
        let mut cs = s;
        while e - cs > max_len {
            out.push(SpeechSpan {
                start: cs,
                end: cs + max_len,
            });
            cs += max_len;
        }
        out.push(SpeechSpan { start: cs, end: e });
        prev_end = Some(sp.end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, amp: f32) -> Vec<f32> {
        (0..n).map(|i| (i as f32 * 0.07).sin() * amp).collect()
    }

    #[test]
    fn finds_speech_between_silence() -> Result<()> {
        let mut x = vec![0.0005f32; 16_000];
        x.extend(tone(16_000, 0.3));
        x.extend(vec![0.0005f32; 16_000]);
        let spans = EnergyVad::default().detect(&x)?;
        assert_eq!(spans.len(), 1);
        assert!((spans[0].start as i64 - 16_000).abs() < 1_000, "{spans:?}");
        assert!((spans[0].end as i64 - 32_000).abs() < 1_000, "{spans:?}");
        Ok(())
    }

    #[test]
    fn chunking_respects_max_len() {
        let spans = [
            SpeechSpan { start: 0, end: 100 },
            SpeechSpan {
                start: 150,
                end: 300,
            },
            SpeechSpan {
                start: 900,
                end: 2_000,
            },
        ];
        let c = chunk_spans(&spans, 2_000, 500, 10, true, &[]);
        assert!(c.iter().all(|s| s.end - s.start <= 500));
        assert_eq!(c[0], SpeechSpan { start: 0, end: 310 });
    }

    #[test]
    fn unmerged_chunks_split_close_pauses_without_overlap() {
        let spans = [
            SpeechSpan {
                start: 100,
                end: 400,
            },
            // 40-sample pause: padded spans would overlap.
            SpeechSpan {
                start: 440,
                end: 800,
            },
            SpeechSpan {
                start: 1_000,
                end: 1_200,
            },
        ];
        let c = chunk_spans(&spans, 2_000, 500, 50, false, &[]);
        assert_eq!(c.len(), 3, "{c:?}");
        assert_eq!(
            c[0],
            SpeechSpan {
                start: 50,
                end: 420
            }
        );
        assert_eq!(
            c[1],
            SpeechSpan {
                start: 420,
                end: 850
            }
        );
        assert_eq!(
            c[2],
            SpeechSpan {
                start: 950,
                end: 1_250
            }
        );
        assert!(c.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn barriers_split_spans_and_block_merging() {
        let spans = [
            SpeechSpan {
                start: 100,
                end: 400,
            },
            SpeechSpan {
                start: 500,
                end: 900,
            },
            SpeechSpan {
                start: 1_000,
                end: 1_200,
            },
        ];
        // Speaker change inside the second span, at 700.
        let c = chunk_spans(&spans, 2_000, 1_500, 50, true, &[700]);
        assert_eq!(
            c,
            vec![
                SpeechSpan {
                    start: 50,
                    end: 700
                },
                SpeechSpan {
                    start: 700,
                    end: 1_250
                },
            ]
        );
        // Change in the pause between the first two spans.
        let c = chunk_spans(&spans, 2_000, 1_500, 50, true, &[450]);
        assert_eq!(
            c[0],
            SpeechSpan {
                start: 50,
                end: 450
            }
        );
        assert_eq!(c[1].start, 450);
        assert_eq!(c.len(), 2);
    }
}
