//! Confidence from cross-model agreement, and ROVER merging (SPEC §5.4).
//!
//! sherpa-onnx does not expose per-token posteriors for every model, so the
//! final pass estimates word confidence from agreement with an independent
//! hypothesis (the live draft, or a second model in accuracy mode): words
//! both systems produced are likely right; words only one produced are
//! flagged for review.

use dictate_align::{align_words, AlignOp};
use dictate_core::Word;

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn time_close(a: &Word, b: &Word, tol_ms: u64) -> bool {
    a.start_ms.abs_diff(b.start_ms) <= tol_ms || a.mid_ms().abs_diff(b.mid_ms()) <= tol_ms
}

/// Scale each word's confidence by agreement with `other`:
/// match → max(c, 0.9) ; substitution → min(c, 0.55) ; unmatched → min(c, 0.45).
pub fn agreement(primary: &mut [Word], other: &[Word]) {
    if other.is_empty() {
        return;
    }
    let ops = align_words(primary, other, |a, b| {
        norm(&a.text) == norm(&b.text) && time_close(a, b, 1500)
    });
    for op in ops {
        match op {
            AlignOp::Match(i, _) => primary[i].confidence = primary[i].confidence.max(0.9),
            AlignOp::Substitute(i, _) => primary[i].confidence = primary[i].confidence.min(0.55),
            AlignOp::Delete(i) => primary[i].confidence = primary[i].confidence.min(0.45),
            AlignOp::Insert(_) => {}
        }
    }
}

/// ROVER-style merge of two hypotheses: keep agreed words; on disagreement
/// prefer the higher-confidence word; an insertion survives only if its
/// confidence beats `insert_threshold`.
pub fn rover(a: &[Word], b: &[Word], insert_threshold: f32) -> Vec<Word> {
    let ops = align_words(a, b, |x, y| norm(&x.text) == norm(&y.text));
    let mut out = Vec::with_capacity(a.len());
    for op in ops {
        match op {
            AlignOp::Match(i, j) => {
                let mut w = a[i].clone();
                w.confidence = a[i].confidence.max(b[j].confidence).max(0.9);
                out.push(w);
            }
            AlignOp::Substitute(i, j) => {
                let mut w = if b[j].confidence > a[i].confidence {
                    b[j].clone()
                } else {
                    a[i].clone()
                };
                w.confidence = w.confidence.min(0.6);
                out.push(w);
            }
            AlignOp::Delete(i) if a[i].confidence >= insert_threshold => out.push(a[i].clone()),
            AlignOp::Insert(j) if b[j].confidence >= insert_threshold => out.push(b[j].clone()),
            _ => {}
        }
    }
    out.sort_by_key(|w| w.start_ms);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(t: &str, c: f32) -> Vec<Word> {
        t.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word::new(w, i as u64 * 300, i as u64 * 300 + 250, c))
            .collect()
    }

    #[test]
    fn agreement_flags_disagreements() {
        let mut p = ws("the cell wall is rigid", 0.8);
        agreement(&mut p, &ws("the sell wall is rigid", 0.8));
        assert!(p[0].confidence >= 0.9 && p[1].confidence <= 0.55);
    }

    #[test]
    fn rover_prefers_confident_words() {
        let a = vec![
            Word::new("the", 0, 100, 0.9),
            Word::new("sell", 100, 200, 0.4),
        ];
        let b = vec![
            Word::new("the", 0, 100, 0.9),
            Word::new("cell", 100, 200, 0.8),
        ];
        let m = rover(&a, &b, 0.5);
        assert_eq!(
            m.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            vec!["the", "cell"]
        );
    }
}
