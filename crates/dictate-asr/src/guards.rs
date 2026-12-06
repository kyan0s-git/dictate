//! Hallucination guards (SPEC §5.4): drop words with no speech under them,
//! collapse decoder loops, and drop stock phrases that Whisper-class models
//! emit on silence/noise.

use dictate_core::Word;
use dictate_diar::vad::SpeechSpan;

const STOCK_PHRASES: &[&str] = &[
    "thanks for watching",
    "thank you for watching",
    "please subscribe",
    "subtitles by",
    "like and subscribe",
    "see you in the next video",
];

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// Remove words whose midpoint is not inside (padded) speech.
pub fn drop_non_speech(words: Vec<Word>, speech_ms: &[(u64, u64)], pad_ms: u64) -> Vec<Word> {
    if speech_ms.is_empty() {
        return words;
    }
    words
        .into_iter()
        .filter(|w| {
            let m = w.mid_ms();
            speech_ms
                .iter()
                .any(|&(s, e)| m + pad_ms >= s && m <= e + pad_ms)
        })
        .collect()
}

pub fn spans_to_ms(spans: &[SpeechSpan], rate: u64, offset_ms: u64) -> Vec<(u64, u64)> {
    spans
        .iter()
        .map(|s| {
            (
                offset_ms + s.start as u64 * 1000 / rate,
                offset_ms + s.end as u64 * 1000 / rate,
            )
        })
        .collect()
}

/// Collapse an n-gram (n = 1..=6) repeated more than `max_repeats` times in a
/// row down to a single occurrence. Returns (words, loops_found).
pub fn collapse_loops(words: Vec<Word>, max_repeats: usize) -> (Vec<Word>, usize) {
    collapse_ngrams(words, 1..=6, max_repeats)
}

/// Collapse a phrase of 7-24 words that is immediately repeated verbatim.
/// People almost never do that; decoders in a loop, and duplicated audio at
/// chunk edges, do (seen in the babble-noise eval case).
pub fn collapse_long_repeats(words: Vec<Word>) -> (Vec<Word>, usize) {
    collapse_ngrams(words, 7..=24, 1)
}

fn collapse_ngrams(
    mut words: Vec<Word>,
    sizes: std::ops::RangeInclusive<usize>,
    max_repeats: usize,
) -> (Vec<Word>, usize) {
    let mut found = 0;
    for n in sizes {
        let mut i = 0;
        while i + n <= words.len() {
            let key: Vec<String> = words[i..i + n].iter().map(|w| norm(&w.text)).collect();
            let mut reps = 1;
            while i + (reps + 1) * n <= words.len()
                && words[i + reps * n..i + (reps + 1) * n]
                    .iter()
                    .map(|w| norm(&w.text))
                    .eq(key.iter().cloned())
            {
                reps += 1;
            }
            if reps > max_repeats {
                found += 1;
                words.drain(i + n..i + reps * n);
                for w in &mut words[i..i + n] {
                    w.confidence = w.confidence.min(0.3);
                }
            }
            i += 1;
        }
    }
    (words, found)
}

/// Drop stock phrases when they fill (almost) a whole chunk.
pub fn drop_stock_phrases(words: Vec<Word>) -> Vec<Word> {
    let text = norm(
        &words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    );
    let t = text.trim();
    if STOCK_PHRASES
        .iter()
        .any(|p| t == *p || (t.starts_with(p) && t.len() < p.len() + 12))
    {
        return Vec::new();
    }
    words
}

/// Apply every guard to one decoded chunk.
pub fn apply(words: Vec<Word>, speech_ms: &[(u64, u64)]) -> Vec<Word> {
    let words = drop_non_speech(words, speech_ms, 300);
    let (words, _) = collapse_loops(words, 3);
    let (words, _) = collapse_long_repeats(words);
    drop_stock_phrases(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(t: &str) -> Vec<Word> {
        t.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word::new(w, i as u64 * 100, i as u64 * 100 + 90, 0.9))
            .collect()
    }

    #[test]
    fn loops_collapse() {
        let (w, n) = collapse_loops(ws("so I think I think I think I think I think yes"), 3);
        let text: Vec<_> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(text, vec!["so", "I", "think", "yes"]);
        assert_eq!(n, 1);
        let (w, n) = collapse_loops(ws("no no we disagree"), 3);
        assert_eq!((w.len(), n), (4, 0));
    }
    #[test]
    fn long_verbatim_repeat_is_collapsed_once() {
        let (w, n) = collapse_long_repeats(ws(
            "she said just the one with all the splendor and magnificence just the one with all the splendor and magnificence then left",
        ));
        assert_eq!(n, 1);
        assert_eq!(
            w.iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            "she said just the one with all the splendor and magnificence then left"
        );
        // A short phrase said twice is normal speech and stays.
        let (w, n) = collapse_long_repeats(ws("very good very good thank you"));
        assert_eq!((w.len(), n), (6, 0));
    }

    #[test]
    fn non_speech_and_stock() {
        let w = drop_non_speech(ws("a b c d"), &[(0, 150)], 0);
        assert_eq!(w.len(), 2);
        assert!(drop_stock_phrases(ws("Thanks for watching!")).is_empty());
        assert_eq!(
            drop_stock_phrases(ws("thanks for watching the lab demo today everyone")).len(),
            8
        );
    }
}
