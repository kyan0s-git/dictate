//! Overlapped speech. Where the diarizer hears two or more people at once,
//! a single-channel recogniser transcribes one voice at best (often none:
//! Parakeet tends to drop such stretches). Each overlapping speaker is
//! extracted with a target-speaker model, using a voice sample cut from
//! that speaker's own turns where nobody else talks, and transcribed on
//! its own. The result replaces the main pass's words in that stretch when
//! it holds at least as many words.

use dictate_align::SpeakerTurn;
use dictate_asr::longform::split_quiet;
use dictate_asr::{guards, AsrEngine, DecodeOptions};
use dictate_core::{Result, SpeakerId, Word};
use dictate_diar::vad::SpeechSpan;
use dictate_diar::{VoiceExtractor, VOICE_SAMPLE_MS};
use std::collections::BTreeMap;

const RATE: u64 = 16;
/// Overlaps shorter than this (backchannels, turn-change jitter) are left
/// to the main pass.
pub const MIN_OVERLAP_MS: u64 = 400;
/// Overlaps closer than this are handled as one region.
pub const MERGE_GAP_MS: u64 = 1_000;
/// Audio on each side of a region given to the extractor and recogniser,
/// so words at the edges are heard whole.
pub const CONTEXT_MS: u64 = 1_000;
/// Words whose middle lies within this distance of a region belong to it.
pub const REPLACE_PAD_MS: u64 = 300;
/// Voice samples are cut from clean stretches of at least this length...
pub const MIN_CLEAN_MS: u64 = 1_000;
/// ...up to this much in total.
pub const MAX_SAMPLE_MS: u64 = 6_000;
/// Silence between the windows of one speaker sent to the extractor at once.
const JOIN_GAP_MS: u64 = 500;

/// A stretch where at least two speakers talk at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speakers: Vec<SpeakerId>,
}

/// Times where two or more distinct speakers' turns overlap for at least
/// [`MIN_OVERLAP_MS`], merged when closer than [`MERGE_GAP_MS`], with the
/// speakers whose turns touch each merged stretch.
pub fn regions(turns: &[SpeakerTurn]) -> Vec<Region> {
    let mut edges: Vec<(u64, i32, u32)> = Vec::new();
    for t in turns.iter().filter(|t| t.end_ms > t.start_ms) {
        edges.push((t.start_ms, 1, t.speaker.0));
        edges.push((t.end_ms, -1, t.speaker.0));
    }
    // Ends before starts at the same instant: touching turns do not overlap.
    edges.sort_by_key(|&(t, d, _)| (t, d));
    let mut active: BTreeMap<u32, i32> = BTreeMap::new();
    let mut raw: Vec<(u64, u64)> = Vec::new();
    let mut since: Option<u64> = None;
    for (t, d, s) in edges {
        let e = active.entry(s).or_default();
        *e += d;
        if *e <= 0 {
            active.remove(&s);
        }
        match (active.len() >= 2, since) {
            (true, None) => since = Some(t),
            (false, Some(a)) => {
                if t - a >= MIN_OVERLAP_MS {
                    raw.push((a, t));
                }
                since = None;
            }
            _ => {}
        }
    }
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (a, z) in raw {
        match merged.last_mut() {
            Some(m) if a <= m.1 + MERGE_GAP_MS => m.1 = m.1.max(z),
            _ => merged.push((a, z)),
        }
    }
    merged
        .into_iter()
        .map(|(a, z)| {
            let mut speakers: Vec<SpeakerId> = turns
                .iter()
                .filter(|t| t.start_ms < z && t.end_ms > a)
                .map(|t| t.speaker)
                .collect();
            speakers.sort_by_key(|s| s.0);
            speakers.dedup();
            Region {
                start_ms: a,
                end_ms: z,
                speakers,
            }
        })
        .collect()
}

/// Per speaker, the stretches (ms) of their turns where nobody else talks,
/// longest first, at least [`MIN_CLEAN_MS`] each and up to [`MAX_SAMPLE_MS`]
/// in total. Speakers with less than [`VOICE_SAMPLE_MS`] get none.
pub fn voice_samples(turns: &[SpeakerTurn]) -> BTreeMap<SpeakerId, Vec<(u64, u64)>> {
    let mut clean: BTreeMap<SpeakerId, Vec<(u64, u64)>> = BTreeMap::new();
    for t in turns {
        let mut parts = vec![(t.start_ms, t.end_ms)];
        for o in turns.iter().filter(|o| o.speaker != t.speaker) {
            parts = parts
                .into_iter()
                .flat_map(|(a, z)| {
                    if o.end_ms <= a || o.start_ms >= z {
                        vec![(a, z)]
                    } else {
                        vec![(a, o.start_ms.max(a)), (o.end_ms.min(z), z)]
                    }
                })
                .filter(|(a, z)| z > a)
                .collect();
        }
        clean.entry(t.speaker).or_default().extend(parts);
    }
    clean
        .into_iter()
        .filter_map(|(s, mut parts)| {
            parts.retain(|(a, z)| z - a >= MIN_CLEAN_MS);
            parts.sort_by_key(|(a, z)| std::cmp::Reverse(z - a));
            let mut total = 0;
            let mut pick = Vec::new();
            for (a, z) in parts {
                if total >= MAX_SAMPLE_MS {
                    break;
                }
                let take = (z - a).min(MAX_SAMPLE_MS - total);
                pick.push((a, a + take));
                total += take;
            }
            (total >= VOICE_SAMPLE_MS).then_some((s, pick))
        })
        .collect()
}

/// What the overlap pass did, for logs and the eval.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlapStats {
    pub regions: usize,
    pub replaced: usize,
    pub words_before: usize,
    pub words_after: usize,
    /// Audio sent through the extractor, ms.
    pub extracted_ms: u64,
}

fn slice(pcm: &[f32], a_ms: u64, z_ms: u64) -> &[f32] {
    let a = ((a_ms * RATE) as usize).min(pcm.len());
    let z = ((z_ms * RATE) as usize).clamp(a, pcm.len());
    &pcm[a..z]
}

/// Re-transcribe overlapped stretches speaker by speaker and splice the
/// result into `words` (the main pass's words, any order). Words from the
/// overlap pass carry their speaker and the `overlap` flag.
pub fn transcribe_overlaps(
    asr: &mut dyn AsrEngine,
    extractor: &mut dyn VoiceExtractor,
    pcm: &[f32],
    turns: &[SpeakerTurn],
    words: Vec<Word>,
    decode: &DecodeOptions,
) -> Result<(Vec<Word>, OverlapStats)> {
    let regs = regions(turns);
    let samples = voice_samples(turns);
    let total_ms = pcm.len() as u64 / RATE;
    let mut stats = OverlapStats {
        regions: regs.len(),
        ..Default::default()
    };
    // Words per region and speaker from the extracted audio.
    let mut found: Vec<Vec<Word>> = vec![Vec::new(); regs.len()];
    let mut covered: Vec<usize> = vec![0; regs.len()];
    for (&spk, parts) in &samples {
        let mine: Vec<usize> = (0..regs.len())
            .filter(|&i| regs[i].speakers.contains(&spk))
            .collect();
        if mine.is_empty() {
            continue;
        }
        let sample: Vec<f32> = parts
            .iter()
            .flat_map(|&(a, z)| slice(pcm, a, z).iter().copied())
            .collect();
        // One extractor call per speaker: windows joined by short silences.
        let windows: Vec<(u64, u64)> = mine
            .iter()
            .map(|&i| {
                (
                    regs[i].start_ms.saturating_sub(CONTEXT_MS),
                    (regs[i].end_ms + CONTEXT_MS).min(total_ms),
                )
            })
            .collect();
        let gap = vec![0.0f32; (JOIN_GAP_MS * RATE) as usize];
        let mut joined = Vec::new();
        let mut at = Vec::new();
        for &(a, z) in &windows {
            at.push(joined.len());
            joined.extend_from_slice(slice(pcm, a, z));
            joined.extend_from_slice(&gap);
        }
        stats.extracted_ms += joined.len() as u64 / RATE;
        let clean = extractor.extract(&sample, &joined)?;
        for (k, &i) in mine.iter().enumerate() {
            let (a, z) = windows[k];
            let len = slice(pcm, a, z).len();
            let audio = &clean[at[k]..(at[k] + len).min(clean.len())];
            let piece = (asr.max_chunk_secs().max(1.0) * 16_000.0) as usize;
            let mut w = Vec::new();
            for p in split_quiet(
                audio,
                SpeechSpan {
                    start: 0,
                    end: audio.len(),
                },
                piece,
            ) {
                w.extend(asr.transcribe(
                    &audio[p.start..p.end],
                    a + p.start as u64 / RATE,
                    decode,
                )?);
            }
            let w = guards::apply(w, &[(a, z)]);
            let (lo, hi) = (
                regs[i].start_ms.saturating_sub(REPLACE_PAD_MS),
                regs[i].end_ms + REPLACE_PAD_MS,
            );
            found[i].extend(
                w.into_iter()
                    .filter(|w| (lo..hi).contains(&w.mid_ms()))
                    .map(|mut w| {
                        w.speaker = Some(spk);
                        w.overlap = true;
                        w
                    }),
            );
            covered[i] += 1;
        }
    }
    let mut out = words;
    for (i, r) in regs.iter().enumerate() {
        if covered[i] < r.speakers.len() {
            continue;
        }
        let (lo, hi) = (
            r.start_ms.saturating_sub(REPLACE_PAD_MS),
            r.end_ms + REPLACE_PAD_MS,
        );
        let inside: Vec<usize> = (0..out.len())
            .filter(|&k| (lo..hi).contains(&out[k].mid_ms()))
            .collect();
        let before = inside.len();
        let added = merge_extracted(&mut out, &inside, std::mem::take(&mut found[i]));
        if added > 0 {
            stats.replaced += 1;
            stats.words_before += before;
            stats.words_after += before + added;
        }
    }
    out.sort_by_key(|w| w.start_ms);
    Ok((out, stats))
}

/// Two words are the same when their texts match (case and punctuation
/// aside) and their midpoints are this close.
const SAME_WORD_MS: u64 = 1_000;

fn norm(t: &str) -> String {
    t.chars()
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Merge words transcribed from extracted voices into `out`. The main pass
/// usually has the dominant voice right, so its words stay; an extracted
/// word matching one of them (same text, close in time) only gives that
/// word its speaker and the overlap flag. Extracted words with no match are
/// what the main pass dropped, and are added. Returns how many were added.
/// `inside` indexes the main words in the region.
fn merge_extracted(out: &mut Vec<Word>, inside: &[usize], extracted: Vec<Word>) -> usize {
    let mut used = vec![false; inside.len()];
    let mut add = Vec::new();
    for e in extracted {
        let key = norm(&e.text);
        let hit = inside.iter().enumerate().find(|(j, &k)| {
            !used[*j]
                && norm(&out[k].text) == key
                && out[k].mid_ms().abs_diff(e.mid_ms()) <= SAME_WORD_MS
        });
        match hit {
            Some((j, &k)) => {
                used[j] = true;
                out[k].speaker = e.speaker;
                out[k].overlap = true;
            }
            None if !key.is_empty() => add.push(e),
            None => {}
        }
    }
    let n = add.len();
    out.extend(add);
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(a: u64, z: u64, s: u32) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: a,
            end_ms: z,
            speaker: SpeakerId(s),
            confidence: 1.0,
        }
    }

    #[test]
    fn overlap_regions() {
        let turns = [
            t(0, 10_000, 0),
            t(9_000, 20_000, 1),  // 1 s overlap with 0
            t(19_800, 25_000, 0), // 0.2 s: too short
            t(21_000, 21_500, 2), // overlaps 0 for 0.5 s, 1.5 s after the first: separate
            t(30_000, 31_000, 1),
            t(30_000, 31_000, 1), // same speaker twice: not an overlap
        ];
        let r = regions(&turns);
        assert_eq!(
            r,
            vec![
                Region {
                    start_ms: 9_000,
                    end_ms: 10_000,
                    speakers: vec![SpeakerId(0), SpeakerId(1)]
                },
                Region {
                    start_ms: 21_000,
                    end_ms: 21_500,
                    speakers: vec![SpeakerId(0), SpeakerId(2)]
                },
            ]
        );
    }

    #[test]
    fn close_overlaps_merge() {
        let turns = [t(0, 5_000, 0), t(4_000, 9_000, 1), t(5_500, 7_000, 0)];
        // 4.0-5.0 and 5.5-7.0 are 0.5 s apart: one region.
        assert_eq!(regions(&turns).len(), 1);
        assert_eq!(
            (regions(&turns)[0].start_ms, regions(&turns)[0].end_ms),
            (4_000, 7_000)
        );
    }

    #[test]
    fn samples_come_from_clean_stretches() {
        let turns = [t(0, 10_000, 0), t(8_000, 12_000, 1), t(20_000, 22_000, 1)];
        let s = voice_samples(&turns);
        // Speaker 0: 0-8 s clean, capped at 6 s.
        assert_eq!(s[&SpeakerId(0)], vec![(0, 6_000)]);
        // Speaker 1: 10-12 s and 20-22 s clean.
        assert_eq!(s[&SpeakerId(1)], vec![(10_000, 12_000), (20_000, 22_000)]);
        // Under 3 s of clean speech: no sample.
        let s = voice_samples(&[t(0, 2_000, 0), t(5_000, 9_000, 1)]);
        assert!(!s.contains_key(&SpeakerId(0)) && s.contains_key(&SpeakerId(1)));
    }

    #[test]
    fn extracted_words_add_only_what_the_main_pass_missed() {
        let w = |t: &str, a: u64, s: Option<u32>| {
            let mut w = Word::new(t, a, a + 300, 0.9);
            w.speaker = s.map(SpeakerId);
            w
        };
        let mut out = vec![
            w("so", 0, Some(0)),
            w("we", 400, Some(0)),
            w("agree", 800, Some(0)),
        ];
        // Speaker 0's extracted voice repeats two main words (one with
        // different case); speaker 1 said "yes" under them.
        let extracted = vec![
            w("So,", 50, Some(0)),
            w("agree", 900, Some(0)),
            w("yes", 500, Some(1)),
        ];
        let added = merge_extracted(&mut out, &[0, 1, 2], extracted);
        assert_eq!(added, 1);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3].text, "yes");
        assert_eq!(out[3].speaker, Some(SpeakerId(1)));
        assert!(out[0].overlap && !out[1].overlap && out[2].overlap);
    }
}
