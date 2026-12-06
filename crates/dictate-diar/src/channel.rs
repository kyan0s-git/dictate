//! Channel-aware labelling (SPEC D8): mic channel → "You" (speaker 0), the
//! system-audio channel is diarized separately into speakers 1..n. Mic bleed
//! (remote voices leaking into the mic) is suppressed by comparing channel
//! energy frame by frame.

use crate::vad::{SpeechSpan, Vad};
use crate::{DiarizeOptions, Diarizer, SpeakerTurn};
use dictate_core::{Result, SpeakerId};

pub const YOU: SpeakerId = SpeakerId(0);

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// Keep only mic speech frames where the mic is meaningfully louder than the
/// system channel (else it is bleed from the speakers).
pub fn suppress_bleed(
    mic_spans: &[SpeechSpan],
    mic: &[f32],
    system: &[f32],
    frame: usize,
    ratio: f32,
) -> Vec<SpeechSpan> {
    let mut out = Vec::new();
    for sp in mic_spans {
        let mut cur: Option<usize> = None;
        let mut i = sp.start;
        while i < sp.end {
            let e = (i + frame).min(sp.end);
            let m = rms(&mic[i..e.min(mic.len())]);
            let s = system.get(i..e.min(system.len())).map_or(0.0, rms);
            let own = m > s * ratio;
            match (own, cur) {
                (true, None) => cur = Some(i),
                (false, Some(st)) => {
                    out.push(SpeechSpan { start: st, end: i });
                    cur = None;
                }
                _ => {}
            }
            i = e;
        }
        if let Some(st) = cur {
            out.push(SpeechSpan {
                start: st,
                end: sp.end,
            });
        }
    }
    out.retain(|s| s.end - s.start >= frame * 3);
    out
}

pub fn spans_to_turns(spans: &[SpeechSpan], speaker: SpeakerId, rate: u64) -> Vec<SpeakerTurn> {
    spans
        .iter()
        .map(|s| SpeakerTurn {
            start_ms: s.start as u64 * 1000 / rate,
            end_ms: s.end as u64 * 1000 / rate,
            speaker,
            confidence: 1.0,
        })
        .collect()
}

/// Full channel-aware diarization for a two-channel (mic, system) recording.
pub fn diarize_two_channel(
    mic: &[f32],
    system: &[f32],
    vad: &mut dyn Vad,
    diarizer: &mut dyn Diarizer,
    opts: &DiarizeOptions,
) -> Result<Vec<SpeakerTurn>> {
    let mic_spans = vad.detect(mic)?;
    let own = suppress_bleed(&mic_spans, mic, system, 480, 1.5);
    let mut turns = spans_to_turns(&own, YOU, 16_000);
    let remote = diarizer.diarize(system, opts)?;
    turns.extend(remote.into_iter().map(|t| SpeakerTurn {
        speaker: SpeakerId(t.speaker.0 + 1),
        ..t
    }));
    turns.sort_by_key(|t| (t.start_ms, t.speaker));
    Ok(turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bleed_is_removed() {
        let n = 16_000;
        let mut mic = vec![0.0f32; n * 2];
        let mut sys = vec![0.0f32; n * 2];
        // First second: user talks (mic loud). Second: remote talks, leaks into mic quietly.
        for i in 0..n {
            mic[i] = (i as f32 * 0.07).sin() * 0.5;
            sys[n + i] = (i as f32 * 0.05).sin() * 0.5;
            mic[n + i] = sys[n + i] * 0.2;
        }
        let spans = [SpeechSpan {
            start: 0,
            end: 2 * n,
        }];
        let own = suppress_bleed(&spans, &mic, &sys, 480, 1.5);
        assert_eq!(own.len(), 1);
        assert!(own[0].end <= n + 480, "{own:?}");
    }
}
