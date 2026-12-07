//! Word → speaker assignment and segment building (SPEC §5.6).

use dictate_core::transcript::{Segment, Word};
use dictate_core::SpeakerId;
use serde::{Deserialize, Serialize};

/// A diarization output interval. Turns of different speakers may overlap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpeakerTurn {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: SpeakerId,
    /// Diarizer confidence in [0, 1] (1.0 when unknown).
    pub confidence: f32,
}

fn overlap(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    a1.min(b1).saturating_sub(a0.max(b0))
}

/// Assign each word the speaker covering most of its span (midpoint as a
/// tie-break); mark `overlap` when another speaker is active at the midpoint.
/// Words outside every turn take the nearest turn within 1 s. Words that
/// already have a speaker (transcribed from one extracted voice) keep it.
pub fn assign_speakers(words: &mut [Word], turns: &[SpeakerTurn]) {
    for w in words.iter_mut() {
        if w.speaker.is_some() {
            w.overlap |= turns
                .iter()
                .filter(|t| t.start_ms <= w.mid_ms() && w.mid_ms() < t.end_ms)
                .count()
                > 1;
            continue;
        }
        let (s, e) = (w.start_ms, w.end_ms.max(w.start_ms + 1));
        let mid = w.mid_ms();
        let mut best: Option<(u64, bool, SpeakerId)> = None;
        let mut active_at_mid = 0usize;
        for t in turns {
            let cover = overlap(s, e, t.start_ms, t.end_ms);
            let has_mid = t.start_ms <= mid && mid < t.end_ms;
            if has_mid {
                active_at_mid += 1;
            }
            if cover == 0 && !has_mid {
                continue;
            }
            let cand = (cover, has_mid, t.speaker);
            if best.is_none_or(|b| (cand.0, cand.1) > (b.0, b.1)) {
                best = Some(cand);
            }
        }
        w.speaker = best.map(|b| b.2).or_else(|| {
            turns
                .iter()
                .map(|t| {
                    let gap = if mid < t.start_ms {
                        t.start_ms - mid
                    } else {
                        mid.saturating_sub(t.end_ms)
                    };
                    (gap, t.speaker)
                })
                .filter(|(g, _)| *g <= 1000)
                .min_by_key(|(g, _)| *g)
                .map(|(_, sp)| sp)
        });
        w.overlap = active_at_mid > 1;
    }
}

/// In stretches where several people talk at once (consecutive words that
/// all carry the `overlap` flag), put each speaker's words together, in
/// the order the speakers started, so each reads as one segment instead of
/// alternating word by word. `words` must be sorted by start time.
pub fn unweave_overlaps(words: &mut [Word]) {
    let mut i = 0;
    while i < words.len() {
        if !words[i].overlap {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < words.len() && words[j].overlap {
            j += 1;
        }
        let run = &mut words[i..j];
        let mut first: Vec<(Option<SpeakerId>, u64)> = Vec::new();
        for w in run.iter() {
            if !first.iter().any(|(s, _)| *s == w.speaker) {
                first.push((w.speaker, w.start_ms));
            }
        }
        if first.len() > 1 {
            run.sort_by_key(|w| {
                let rank = first.iter().position(|(s, _)| *s == w.speaker).unwrap_or(0);
                (rank, w.start_ms)
            });
        }
        i = j;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SegmentationOptions {
    /// Break a segment on silence longer than this.
    pub max_pause_ms: u64,
    /// Break after sentence-final punctuation once a segment is this long.
    pub soft_max_ms: u64,
    /// Always break once a segment reaches this length.
    pub hard_max_ms: u64,
}

impl Default for SegmentationOptions {
    fn default() -> Self {
        Self {
            max_pause_ms: 1200,
            soft_max_ms: 15_000,
            hard_max_ms: 30_000,
        }
    }
}

fn ends_sentence(w: &str) -> bool {
    w.ends_with(['.', '?', '!'])
}

/// Group consecutive words into segments (ids are 0..n in order).
pub fn build_segments(words: Vec<Word>, opts: SegmentationOptions) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut cur: Vec<Word> = Vec::new();
    let flush = |cur: &mut Vec<Word>, out: &mut Vec<Segment>| {
        if let (Some(first), Some(last)) = (cur.first(), cur.last()) {
            out.push(Segment {
                id: out.len() as u32,
                speaker: first.speaker,
                start_ms: first.start_ms,
                end_ms: last.end_ms,
                words: std::mem::take(cur),
            });
        }
    };
    for w in words {
        if let (Some(first), Some(last)) = (cur.first(), cur.last()) {
            let len = w.end_ms.saturating_sub(first.start_ms);
            let brk = w.speaker != first.speaker
                || w.start_ms.saturating_sub(last.end_ms) > opts.max_pause_ms
                || len > opts.hard_max_ms
                || (ends_sentence(&last.text)
                    && last.end_ms.saturating_sub(first.start_ms) > opts.soft_max_ms);
            if brk {
                flush(&mut cur, &mut out);
            }
        }
        cur.push(w);
    }
    flush(&mut cur, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(s: u64, e: u64, sp: u32) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: s,
            end_ms: e,
            speaker: SpeakerId(sp),
            confidence: 1.0,
        }
    }

    #[test]
    fn overlapped_words_are_grouped_per_speaker() {
        let w = |t: &str, a: u64, s: u32, ov: bool| Word {
            speaker: Some(SpeakerId(s)),
            overlap: ov,
            ..Word::new(t, a, a + 100, 1.0)
        };
        let mut words = vec![
            w("hello", 0, 0, false),
            w("so", 1_000, 0, true),
            w("yes", 1_100, 1, true),
            w("we", 1_200, 0, true),
            w("right", 1_300, 1, true),
            w("go", 1_400, 0, true),
            w("ok", 3_000, 1, false),
        ];
        unweave_overlaps(&mut words);
        let order: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(order, ["hello", "so", "we", "go", "yes", "right", "ok"]);
        let segs = build_segments(words, SegmentationOptions::default());
        assert_eq!(
            segs.iter()
                .map(|s| s.speaker.map(|x| x.0))
                .collect::<Vec<_>>(),
            [Some(0), Some(1), Some(1)]
        );
    }

    #[test]
    fn assigns_by_coverage_and_marks_overlap() {
        let mut words = vec![
            Word::new("a", 0, 400, 1.0),
            Word::new("b", 850, 950, 1.0),
            Word::new("c", 1100, 1300, 1.0),
            Word::new("d", 5000, 5100, 1.0),
            Word::new("e", 2500, 2600, 1.0),
        ];
        let turns = [turn(0, 1000, 1), turn(800, 2000, 2)];
        assign_speakers(&mut words, &turns);
        assert_eq!(words[0].speaker, Some(SpeakerId(1)));
        assert!(words[1].overlap && !words[0].overlap);
        assert_eq!(words[2].speaker, Some(SpeakerId(2)));
        assert_eq!(words[3].speaker, None);
        assert_eq!(
            words[4].speaker,
            Some(SpeakerId(2)),
            "nearest turn within 1 s"
        );
    }

    #[test]
    fn segments_break_on_speaker_and_pause() {
        let mut w = vec![
            Word::new("Hi.", 0, 300, 1.0),
            Word::new("there", 400, 700, 1.0),
            Word::new("Yes", 800, 1000, 1.0),
            Word::new("later", 5000, 5300, 1.0),
        ];
        w[0].speaker = Some(SpeakerId(1));
        w[1].speaker = Some(SpeakerId(1));
        w[2].speaker = Some(SpeakerId(2));
        w[3].speaker = Some(SpeakerId(2));
        let segs = build_segments(w, SegmentationOptions::default());
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].text(), "Hi. there");
        assert_eq!(segs[2].id, 2);
    }
}
