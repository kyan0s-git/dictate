//! Long-form transcription with VAD chunking, retries, gaps and checkpoints
//! (SPEC §5.2, §8.3).

use crate::{guards, AsrEngine, DecodeOptions};
use dictate_core::{DictateError, Result, Word};
use dictate_diar::vad::{chunk_spans, SpeechSpan, Vad};

const RATE: usize = 16_000;

#[derive(Debug, Clone)]
pub struct LongformOptions {
    pub pad_ms: u64,
    /// Skip chunks before this index (resume after a crash).
    pub resume_from_chunk: usize,
    /// Apply hallucination guards.
    pub guards: bool,
    /// Times chunks must not span, e.g. speaker changes from diarization:
    /// one speaker per chunk keeps models from skipping the other speaker.
    pub barriers: Vec<Barrier>,
}

/// A place a chunk should not span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    pub ms: u64,
    /// The diarizer saw a gap between the two turns, so the cut is safe
    /// even where the VAD hears continuous sound (background talkers fill
    /// the pause). Soft barriers (e.g. the start of an overlapping turn)
    /// are dropped when no VAD pause is near.
    pub hard: bool,
}

impl Default for LongformOptions {
    fn default() -> Self {
        Self {
            pad_ms: 200,
            resume_from_chunk: 0,
            guards: true,
            barriers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LongformResult {
    pub words: Vec<Word>,
    /// Time ranges (ms) that could not be transcribed.
    pub gaps: Vec<(u64, u64)>,
    pub chunks_total: usize,
}

/// Plan ASR chunks for `pcm` (sample ranges).
pub fn plan_chunks(
    engine: &dyn AsrEngine,
    vad: &mut dyn Vad,
    pcm: &[f32],
    pad_ms: u64,
    barriers: &[Barrier],
) -> Result<Vec<SpeechSpan>> {
    Ok(plan(engine, vad, pcm, pad_ms, barriers)?.0)
}

/// (chunks, VAD speech spans).
fn plan(
    engine: &dyn AsrEngine,
    vad: &mut dyn Vad,
    pcm: &[f32],
    pad_ms: u64,
    barriers: &[Barrier],
) -> Result<(Vec<SpeechSpan>, Vec<SpeechSpan>)> {
    let speech = vad.detect(pcm)?;
    let barriers = if engine.prefers_single_speaker_chunks() {
        snap_to_pauses(barriers, &speech, RATE)
    } else {
        Vec::new()
    };
    let max_len = (engine.max_chunk_secs() * RATE as f32) as usize;
    let chunks = chunk_spans(
        &speech,
        pcm.len(),
        max_len.max(RATE),
        (pad_ms as usize * RATE) / 1000,
        true,
        &barriers,
    );
    Ok((chunks, speech))
}

/// Move each barrier into the nearest pause between speech spans, at most
/// one second away. With no pause near, a hard barrier stays where it is
/// and a soft one is dropped: cutting inside overlapped speech costs more
/// accuracy than it saves. Returns sorted, unique sample positions.
fn snap_to_pauses(barriers: &[Barrier], speech: &[SpeechSpan], rate: usize) -> Vec<usize> {
    let max_shift = rate; // 1 s
    let mut out: Vec<usize> = barriers
        .iter()
        .filter_map(|bar| {
            let b = (bar.ms as usize * rate) / 1000;
            speech
                .windows(2)
                .filter(|w| w[1].start > w[0].end)
                .map(|w| (w[0].end, w[1].start))
                .filter(|&(a, z)| b + max_shift >= a && b <= z + max_shift)
                .min_by_key(|&(a, z)| if b < a { a - b } else { b.saturating_sub(z) })
                .map(|(a, z)| a + (z - a) / 2)
                .or(bar.hard.then_some(b))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// For models without timestamps, words come back spread evenly over the
/// whole chunk, pauses included. Re-map those times onto the speech inside
/// the chunk so words do not land in pauses (where seeking would miss them).
fn squeeze_into_speech(words: &mut [Word], chunk: SpeechSpan, speech: &[SpeechSpan]) {
    let parts: Vec<(usize, usize)> = speech
        .iter()
        .filter_map(|s| {
            let (a, b) = (s.start.max(chunk.start), s.end.min(chunk.end));
            (a < b).then_some((a, b))
        })
        .collect();
    let total: usize = parts.iter().map(|(a, b)| b - a).sum();
    let len = chunk.end - chunk.start;
    if parts.len() < 2 || total == 0 || len == 0 {
        return;
    }
    // A position exactly at a pause belongs to the next span for a start and
    // to the previous span for an end.
    let map = |t_ms: u64, is_end: bool| -> u64 {
        let rel = ((t_ms as usize * RATE) / 1000)
            .saturating_sub(chunk.start)
            .min(len);
        let mut pos = rel * total / len;
        for &(a, b) in &parts {
            if pos < b - a || (is_end && pos == b - a) {
                return ms(a + pos);
            }
            pos -= b - a;
        }
        ms(parts.last().map_or(chunk.end, |p| p.1))
    };
    for w in words {
        let start = map(w.start_ms, false);
        w.end_ms = map(w.end_ms, true).max(start + 1);
        w.start_ms = start;
    }
}

/// Parakeet-style models (those that prefer single-speaker chunks) can
/// return almost nothing for a chunk where several voices overlap or
/// talkers babble in the background. Such a chunk is decoded again in
/// shorter pieces and, when a fallback recogniser is installed, by that
/// recogniser; the result with clearly more words wins. Swept on babble
/// and AMI (docs/BENCHMARKS.md): 2.5 words per second of VAD speech beat
/// 1.5 and 2.0 and matched 3.0 at lower cost; clean speech was unaffected.
pub const SPARSE_WORDS_PER_S: f32 = 2.5;
/// Only chunks with at least this much VAD speech are checked.
pub const SPARSE_MIN_SPEECH_MS: u64 = 3_000;
/// Target length of the pieces of a sparse chunk.
pub const SPARSE_PIECE_MS: u64 = 3_000;

/// VAD speech inside `span`, in ms.
fn speech_ms_in(span: SpeechSpan, speech: &[SpeechSpan]) -> u64 {
    speech
        .iter()
        .map(|s| ms(s.end.min(span.end).saturating_sub(s.start.max(span.start))))
        .sum()
}

/// Cut `span` into pieces of about `piece` samples, each cut at the
/// quietest 20 ms frame within 0.5 s of its target.
pub fn split_quiet(pcm: &[f32], span: SpeechSpan, piece: usize) -> Vec<SpeechSpan> {
    let len = span.end - span.start;
    let n = len.div_ceil(piece.max(1));
    if n < 2 {
        return vec![span];
    }
    let frame = RATE / 50;
    let reach = RATE / 2;
    let energy = |a: usize| -> f32 {
        pcm[a..(a + frame).min(pcm.len())]
            .iter()
            .map(|x| x * x)
            .sum()
    };
    let mut cuts = vec![span.start];
    for k in 1..n {
        let target = span.start + k * len / n;
        let lo = target
            .saturating_sub(reach)
            .max(cuts[cuts.len() - 1] + frame);
        let hi = (target + reach).min(span.end.saturating_sub(frame));
        let cut = (lo..hi.max(lo + 1))
            .step_by(frame)
            .min_by(|&a, &b| energy(a).total_cmp(&energy(b)))
            .unwrap_or(target);
        cuts.push(cut);
    }
    cuts.push(span.end);
    cuts.windows(2)
        .filter(|w| w[1] > w[0])
        .map(|w| SpeechSpan {
            start: w[0],
            end: w[1],
        })
        .collect()
}

fn ms(sample: usize) -> u64 {
    (sample as u64 * 1000) / RATE as u64
}

fn decode_with_retry(
    engine: &mut dyn AsrEngine,
    pcm: &[f32],
    span: SpeechSpan,
    opts: &DecodeOptions,
    depth: u8,
) -> (Vec<Word>, Vec<(u64, u64)>) {
    let slice = &pcm[span.start..span.end];
    match engine.transcribe(slice, ms(span.start), opts) {
        Ok(w) => (w, Vec::new()),
        Err(e) if depth < 2 && span.end - span.start > RATE * 2 => {
            tracing::warn!(code = %e.code(), depth, "chunk failed; retrying in halves");
            let mid = span.start + (span.end - span.start) / 2;
            let (mut w1, mut g1) = decode_with_retry(
                engine,
                pcm,
                SpeechSpan {
                    start: span.start,
                    end: mid,
                },
                opts,
                depth + 1,
            );
            let (w2, g2) = decode_with_retry(
                engine,
                pcm,
                SpeechSpan {
                    start: mid,
                    end: span.end,
                },
                opts,
                depth + 1,
            );
            w1.extend(w2);
            g1.extend(g2);
            (w1, g1)
        }
        Err(e) => {
            tracing::error!(code = %e.code(), "chunk could not be transcribed; recording gap");
            (Vec::new(), vec![(ms(span.start), ms(span.end))])
        }
    }
}

/// Transcribe `pcm` chunk by chunk. `on_chunk(index, total, words_so_far)`
/// is called after every chunk so the caller can checkpoint and report
/// progress; returning an error cancels the job.
pub fn transcribe_long(
    engine: &mut dyn AsrEngine,
    vad: &mut dyn Vad,
    pcm: &[f32],
    decode: &DecodeOptions,
    opts: &LongformOptions,
    prior_words: Vec<Word>,
    on_chunk: impl FnMut(usize, usize, &[Word]) -> Result<()>,
) -> Result<LongformResult> {
    transcribe_long_with(engine, None, vad, pcm, decode, opts, prior_words, on_chunk)
}

/// Decode a sparse chunk with `fallback`, in pieces it can take, with word
/// times kept inside speech.
fn decode_fallback(
    fallback: &mut dyn AsrEngine,
    pcm: &[f32],
    span: SpeechSpan,
    speech: &[SpeechSpan],
    decode: &DecodeOptions,
) -> Vec<Word> {
    let piece = (fallback.max_chunk_secs().max(1.0) * RATE as f32) as usize;
    let mut out = Vec::new();
    for p in split_quiet(pcm, span, piece) {
        let (mut w, _) = decode_with_retry(fallback, pcm, p, decode, 0);
        if !fallback.has_word_timestamps() {
            squeeze_into_speech(&mut w, p, speech);
        }
        out.extend(w);
    }
    out
}

/// [`transcribe_long`] with a second recogniser for sparse chunks: when the
/// engine prefers single-speaker chunks and returns too few words for a
/// chunk's speech, the chunk is decoded again in pieces and, if `fallback`
/// is given, by `fallback`; the result with clearly more words is kept.
#[allow(clippy::too_many_arguments)]
pub fn transcribe_long_with(
    engine: &mut dyn AsrEngine,
    mut fallback: Option<&mut (dyn AsrEngine + 'static)>,
    vad: &mut dyn Vad,
    pcm: &[f32],
    decode: &DecodeOptions,
    opts: &LongformOptions,
    prior_words: Vec<Word>,
    mut on_chunk: impl FnMut(usize, usize, &[Word]) -> Result<()>,
) -> Result<LongformResult> {
    let (chunks, speech) = plan(engine, vad, pcm, opts.pad_ms, &opts.barriers)?;
    let spread = !engine.has_word_timestamps();
    let refine = engine.prefers_single_speaker_chunks();
    let total = chunks.len();
    let mut words = prior_words;
    let mut gaps = Vec::new();
    let mut failed_chunks = 0usize;
    let mut attempted = 0usize;
    for (i, span) in chunks.iter().enumerate().skip(opts.resume_from_chunk) {
        let (mut w, mut g) = decode_with_retry(engine, pcm, *span, decode, 0);
        let mut fell_back = false;
        if refine {
            let speech_ms = speech_ms_in(*span, &speech);
            let sparse = (w.len() as f32) < SPARSE_WORDS_PER_S * speech_ms as f32 / 1000.0;
            if speech_ms >= SPARSE_MIN_SPEECH_MS && sparse {
                let piece = (SPARSE_PIECE_MS as usize * RATE) / 1000;
                let pieces = split_quiet(pcm, *span, piece);
                if pieces.len() > 1 {
                    let (mut w2, mut g2) = (Vec::new(), Vec::new());
                    for p in pieces {
                        let (a, b) = decode_with_retry(engine, pcm, p, decode, 0);
                        w2.extend(a);
                        g2.extend(b);
                    }
                    tracing::debug!(
                        before = w.len(),
                        after = w2.len(),
                        speech_ms,
                        "sparse chunk re-decoded in pieces"
                    );
                    if w2.len() > w.len() + w.len() / 4 {
                        w = w2;
                        g = g2;
                    }
                }
                if let Some(fb) = fallback.as_deref_mut() {
                    let wf = decode_fallback(fb, pcm, *span, &speech, decode);
                    tracing::debug!(
                        primary = w.len(),
                        fallback = wf.len(),
                        speech_ms,
                        "sparse chunk decoded by the fallback"
                    );
                    if wf.len() > w.len() + w.len() / 4 {
                        w = wf;
                        g = Vec::new();
                        // Its word times already sit inside speech.
                        fell_back = true;
                    }
                }
            }
        }
        if spread && !fell_back {
            squeeze_into_speech(&mut w, *span, &speech);
        }
        attempted += 1;
        if w.is_empty() && !g.is_empty() {
            failed_chunks += 1;
        }
        if opts.guards {
            let speech = [(ms(span.start), ms(span.end))];
            w = guards::apply(w, &speech);
        }
        words.extend(w);
        gaps.extend(g);
        on_chunk(i + 1, total, &words)?;
    }
    words.sort_by_key(|w| w.start_ms);
    if opts.guards {
        // Repeats can straddle chunks (overlapping context at an edge).
        words = guards::collapse_long_repeats(words).0;
    }
    if attempted > 0 && failed_chunks == attempted {
        return Err(DictateError::Inference(
            "no chunk could be transcribed".into(),
        ));
    }
    Ok(LongformResult {
        words,
        gaps,
        chunks_total: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barriers_snap_into_pauses_or_are_dropped() {
        let speech = [
            SpeechSpan {
                start: 0,
                end: 16_000,
            },
            SpeechSpan {
                start: 24_000,
                end: 48_000,
            },
            SpeechSpan {
                start: 49_000,
                end: 96_000,
            },
        ];
        // 1.4 s: inside the 1.0-1.5 s pause -> its middle (1.25 s).
        // 0.4 s: inside speech, pause 0.6 s away -> snapped.
        // 4.5 s: inside speech, nearest pause 1.4 s away -> dropped.
        let soft = |ms| Barrier { ms, hard: false };
        let b = snap_to_pauses(&[soft(1_400), soft(400), soft(4_500)], &speech, 16_000);
        assert_eq!(b, vec![20_000]);
        // 3.2 s is 0.2 s from the short 3.0-3.06 s pause.
        let b = snap_to_pauses(&[soft(3_200)], &speech, 16_000);
        assert_eq!(b, vec![48_500]);
        // A hard barrier with no pause near stays put.
        let b = snap_to_pauses(
            &[Barrier {
                ms: 4_500,
                hard: true,
            }],
            &speech,
            16_000,
        );
        assert_eq!(b, vec![72_000]);
    }

    #[test]
    fn spread_words_skip_pauses() {
        // Chunk 0-3 s with speech at 0-1 s and 2-3 s: two words spread over
        // the whole chunk would put the second word in the pause.
        let mut w = vec![
            Word::new("a", 0, 1_500, 1.0),
            Word::new("b", 1_500, 3_000, 1.0),
        ];
        let chunk = SpeechSpan {
            start: 0,
            end: 3 * RATE,
        };
        let speech = [
            SpeechSpan {
                start: 0,
                end: RATE,
            },
            SpeechSpan {
                start: 2 * RATE,
                end: 3 * RATE,
            },
        ];
        squeeze_into_speech(&mut w, chunk, &speech);
        assert_eq!((w[0].start_ms, w[0].end_ms), (0, 1_000));
        assert_eq!((w[1].start_ms, w[1].end_ms), (2_000, 3_000));
    }
    use crate::mock::ScriptedEngine;
    use dictate_diar::vad::EnergyVad;

    fn speech(secs: usize) -> Vec<f32> {
        let mut x = Vec::new();
        for s in 0..secs {
            let loud = s % 3 != 2; // 2 s speech, 1 s pause
            x.extend((0..RATE).map(|i| {
                if loud {
                    (i as f32 * 0.07).sin() * 0.3
                } else {
                    0.0003
                }
            }));
        }
        x
    }

    #[test]
    fn chunks_checkpoints_and_resume() -> Result<()> {
        let pcm = speech(9);
        let mut eng = ScriptedEngine::words_per_second(2.0);
        let mut vad = EnergyVad::default();
        let mut calls = Vec::new();
        let r = transcribe_long(
            &mut eng,
            &mut vad,
            &pcm,
            &DecodeOptions::default(),
            &LongformOptions::default(),
            vec![],
            |i, n, _| {
                calls.push((i, n));
                Ok(())
            },
        )?;
        assert!(r.chunks_total >= 1 && !r.words.is_empty() && r.gaps.is_empty());
        assert_eq!(calls.last().map(|c| c.0), Some(r.chunks_total));
        // Resume from the last chunk only.
        let opts = LongformOptions {
            resume_from_chunk: r.chunks_total - 1,
            ..Default::default()
        };
        let mut eng2 = ScriptedEngine::words_per_second(2.0);
        let r2 = transcribe_long(
            &mut eng2,
            &mut vad,
            &pcm,
            &DecodeOptions::default(),
            &opts,
            vec![],
            |_, _, _| Ok(()),
        )?;
        assert_eq!(eng2.calls, 1);
        assert!(r2.words.len() <= r.words.len());
        Ok(())
    }

    #[test]
    fn failing_chunks_become_gaps() -> Result<()> {
        let pcm = speech(9);
        let mut eng = ScriptedEngine::words_per_second(2.0);
        eng.fail_when_longer_than_s = Some(1.5);
        let r = transcribe_long(
            &mut eng,
            &mut EnergyVad::default(),
            &pcm,
            &DecodeOptions::default(),
            &LongformOptions::default(),
            vec![],
            |_, _, _| Ok(()),
        )?;
        assert!(!r.words.is_empty(), "halved retries should succeed");
        let mut always = ScriptedEngine::words_per_second(2.0);
        always.fail_when_longer_than_s = Some(0.0);
        let res = transcribe_long(
            &mut always,
            &mut EnergyVad::default(),
            &pcm,
            &DecodeOptions::default(),
            &LongformOptions::default(),
            vec![],
            |_, _, _| Ok(()),
        );
        assert!(res.is_err());
        Ok(())
    }

    #[test]
    fn sparse_chunks_are_decoded_again_in_pieces() -> Result<()> {
        // Eight seconds of continuous speech between quiet edges: chunks
        // of up to 4 s for which the engine returns nothing, as it can
        // when voices overlap.
        let quiet = vec![0.0003f32; RATE];
        let mut pcm = quiet.clone();
        pcm.extend((0..8 * RATE).map(|i| (i as f32 * 0.07).sin() * 0.3));
        pcm.extend_from_slice(&quiet);
        let run = |single_speaker: bool| -> Result<(usize, usize)> {
            let mut eng = ScriptedEngine::words_per_second(2.0);
            eng.silent_when_longer_than_s = Some(3.5);
            eng.single_speaker = single_speaker;
            let r = transcribe_long(
                &mut eng,
                &mut EnergyVad::default(),
                &pcm,
                &DecodeOptions::default(),
                &LongformOptions::default(),
                vec![],
                |_, _, _| Ok(()),
            )?;
            Ok((r.words.len(), eng.calls))
        };
        let (plain, plain_calls) = run(false)?;
        assert_eq!(plain, 0, "engines that do not ask for it are not retried");
        let (refined, calls) = run(true)?;
        assert!(refined >= 8, "pieces recover the words, got {refined}");
        assert!(calls > plain_calls);
        Ok(())
    }
}
