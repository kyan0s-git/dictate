//! Convert model tokens + timestamps into timed words.

use dictate_core::Word;

/// `tokens[i]` starts at `timestamps[i]` seconds (relative). A token starting
/// with `▁` (SentencePiece) or a space (byte-level BPE) begins a new word.
/// If the model gives no timestamps, words are spread evenly over `dur_s`.
pub fn tokens_to_words(
    tokens: &[String],
    timestamps: Option<&[f32]>,
    dur_s: f32,
    offset_ms: u64,
    text_fallback: &str,
) -> Vec<Word> {
    let ts = match timestamps {
        Some(t) if t.len() == tokens.len() && !tokens.is_empty() => t,
        _ => return spread_words(text_fallback, dur_s, offset_ms),
    };
    let mut words: Vec<(String, f32)> = Vec::new();
    // A bare `▁` (or space) token is a word boundary on its own: Parakeet
    // writes "50%" as `▁` `5` `0` `%`. Remember it for the next token.
    let mut pending_start = false;
    for (tok, &t) in tokens.iter().zip(ts) {
        let starts_word =
            pending_start || tok.starts_with('▁') || tok.starts_with(' ') || words.is_empty();
        let clean = tok.trim_start_matches('▁').trim_start_matches(' ');
        if clean.is_empty() {
            pending_start |= !tok.is_empty();
            continue;
        }
        pending_start = false;
        let is_punct = clean.chars().all(|c| c.is_ascii_punctuation());
        if starts_word && !is_punct {
            words.push((clean.to_string(), t));
        } else if let Some(last) = words.last_mut() {
            last.0.push_str(clean);
        } else {
            words.push((clean.to_string(), t));
        }
    }
    let n = words.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let start = words[i].1.max(0.0);
        let end = if i + 1 < n {
            words[i + 1].1
        } else {
            dur_s.max(start + 0.05)
        };
        let end = end.max(start + 0.02);
        out.push(Word::new(
            words[i].0.clone(),
            offset_ms + (start * 1000.0) as u64,
            offset_ms + (end.min(start + 2.0) * 1000.0) as u64,
            1.0,
        ));
    }
    out
}

/// Evenly spread words over the duration (for models without timestamps).
pub fn spread_words(text: &str, dur_s: f32, offset_ms: u64) -> Vec<Word> {
    let ws: Vec<&str> = text.split_whitespace().collect();
    if ws.is_empty() {
        return Vec::new();
    }
    let total_chars: usize = ws.iter().map(|w| w.chars().count() + 1).sum();
    let ms = (dur_s.max(0.0) * 1000.0) as u64;
    let mut t = offset_ms;
    ws.iter()
        .map(|w| {
            let d = ms * (w.chars().count() as u64 + 1) / total_chars as u64;
            let word = Word::new(*w, t, t + d.max(1), 1.0);
            t += d;
            word
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentencepiece_tokens() {
        let toks: Vec<String> = ["▁Hel", "lo", "▁world", "."]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let w = tokens_to_words(&toks, Some(&[0.0, 0.2, 0.5, 0.9]), 1.0, 1000, "");
        assert_eq!(
            w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            vec!["Hello", "world."]
        );
        assert_eq!((w[0].start_ms, w[0].end_ms), (1000, 1500));
        assert_eq!(w[1].start_ms, 1500);
    }

    /// Parakeet spells a number as a bare `▁` token followed by the digits;
    /// the bare marker still starts a new word ("a 50%", not "a50%").
    #[test]
    fn a_bare_word_marker_starts_the_next_word() {
        let toks: Vec<String> = [
            "▁a", "▁", "5", "0", "%", "▁in", "▁the", "▁late", "▁", "9", "0", "s", ".",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let ts: Vec<f32> = (0..toks.len()).map(|i| i as f32 * 0.1).collect();
        let w = tokens_to_words(&toks, Some(&ts), 2.0, 0, "");
        assert_eq!(
            w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            vec!["a", "50%", "in", "the", "late", "90s."]
        );
        // The number starts at its first digit, not at the bare marker.
        assert_eq!(w[1].start_ms, 200);
    }

    #[test]
    fn fallback_spreads() {
        let w = tokens_to_words(&[], None, 2.0, 0, "one two");
        assert_eq!(w.len(), 2);
        assert!(w[1].start_ms > 0 && w[1].end_ms <= 2000);
    }
}
