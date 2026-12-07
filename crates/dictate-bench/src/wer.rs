use dictate_align::{align_words, AlignOp};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct WerStats {
    pub substitutions: usize,
    pub deletions: usize,
    pub insertions: usize,
    pub reference_words: usize,
}

impl WerStats {
    pub fn wer(&self) -> f64 {
        if self.reference_words == 0 {
            return if self.insertions == 0 { 0.0 } else { 1.0 };
        }
        (self.substitutions + self.deletions + self.insertions) as f64 / self.reference_words as f64
    }

    pub fn add(&mut self, o: WerStats) {
        self.substitutions += o.substitutions;
        self.deletions += o.deletions;
        self.insertions += o.insertions;
        self.reference_words += o.reference_words;
    }
}

/// Hesitations that conversational references transcribe and ASR models
/// usually omit; scored as nothing on both sides, as the Whisper and NIST
/// normalisers do.
const FILLERS: &[&str] = &["uh", "um", "hmm", "mm", "mhm", "ah", "er", "erm", "eh"];

/// Lowercase, strip punctuation (keeping apostrophes), drop hesitation
/// fillers, collapse whitespace — the usual
/// normalisation for leaderboard-style WER.
pub fn normalize(s: &str) -> Vec<String> {
    s.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| !FILLERS.contains(w))
        .map(String::from)
        .collect()
}

pub fn score(reference: &str, hypothesis: &str) -> WerStats {
    let r = normalize(reference);
    let h = normalize(hypothesis);
    let mut s = WerStats {
        reference_words: r.len(),
        ..Default::default()
    };
    for op in align_words(&r, &h, |a, b| a == b) {
        match op {
            AlignOp::Substitute(..) => s.substitutions += 1,
            AlignOp::Delete(_) => s.deletions += 1,
            AlignOp::Insert(_) => s.insertions += 1,
            AlignOp::Match(..) => {}
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wer_basic() {
        let s = score("The cat sat on the mat.", "the cat sat on a mat today");
        assert_eq!((s.substitutions, s.insertions, s.deletions), (1, 1, 0));
        assert!((s.wer() - 2.0 / 6.0).abs() < 1e-9);
        assert_eq!(score("", "").wer(), 0.0);
    }

    #[test]
    fn fillers_are_ignored() {
        let s = score("Um, so the uh plan is fine. Hmm.", "so the plan is fine");
        assert_eq!(s.reference_words, 5);
        assert_eq!(s.wer(), 0.0);
    }
}
