//! Custom vocabulary correction (SPEC §5.4 (b)): replace low-confidence words
//! or n-grams that are a near match for a known term.

use dictate_align::edit::char_distance;
use dictate_core::Word;

#[derive(Debug, Clone)]
pub struct Vocabulary {
    terms: Vec<(String, Vec<String>)>,
}

fn key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

/// Rough phonetic key: lowercase, drop vowels after the first letter,
/// collapse doubled letters and common digraphs.
fn phonetic(s: &str) -> String {
    let s = key(s)
        .replace("ph", "f")
        .replace("ck", "k")
        .replace("ch", "k")
        .replace('z', "s")
        .replace('c', "k");
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && "aeiouyhw".contains(c) {
            continue;
        }
        if out.ends_with(c) {
            continue;
        }
        out.push(c);
    }
    out
}

impl Vocabulary {
    pub fn new<I: IntoIterator<Item = S>, S: AsRef<str>>(terms: I) -> Self {
        let terms = terms
            .into_iter()
            .map(|t| {
                let t = t.as_ref().trim().to_string();
                let parts = t.split_whitespace().map(String::from).collect();
                (t, parts)
            })
            .filter(|(t, _)| !t.is_empty())
            .collect();
        Self { terms }
    }

    pub fn terms(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().map(|(t, _)| t.as_str())
    }

    fn matches(&self, candidate: &str, term: &str) -> bool {
        let (a, b) = (key(candidate), key(term));
        if a.is_empty() || a == b {
            return false;
        }
        let d = char_distance(&a, &b);
        let rel = d as f32 / b.chars().count().max(1) as f32;
        rel <= 0.25 || (rel <= 0.45 && phonetic(candidate) == phonetic(term))
    }

    /// Correct words with confidence below `max_conf`. Returns replacements made.
    pub fn correct(&self, words: &mut Vec<Word>, max_conf: f32) -> usize {
        let mut fixes = 0;
        let mut i = 0;
        while i < words.len() {
            for (term, parts) in &self.terms {
                let n = parts.len();
                if i + n > words.len() {
                    continue;
                }
                let window = &words[i..i + n];
                if window.iter().all(|w| w.confidence > max_conf) {
                    continue;
                }
                let cand = window
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let trailing: String = cand
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_punctuation())
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                if self.matches(&cand, term) {
                    let start = window[0].start_ms;
                    let end = window[n - 1].end_ms;
                    let mut w = window[0].clone();
                    w.text = format!("{term}{trailing}");
                    w.start_ms = start;
                    w.end_ms = end;
                    w.confidence = 0.7;
                    words.splice(i..i + n, std::iter::once(w));
                    fixes += 1;
                    break;
                }
            }
            i += 1;
        }
        fixes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(t: &str, conf: f32) -> Vec<Word> {
        t.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word::new(w, i as u64 * 100, i as u64 * 100 + 90, conf))
            .collect()
    }

    #[test]
    fn corrects_near_misses_only_when_unsure() {
        let v = Vocabulary::new(["mitochondria", "Krebs cycle", "Dr. Okafor"]);
        let mut w = ws("the mitocondria feed the crebs cycle.", 0.4);
        assert_eq!(v.correct(&mut w, 0.6), 2);
        let t: Vec<_> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            t,
            vec!["the", "mitochondria", "feed", "the", "Krebs cycle."]
        );
        let mut sure = ws("the mitocondria", 0.95);
        assert_eq!(v.correct(&mut sure, 0.6), 0);
        let mut unrelated = ws("the cat", 0.1);
        assert_eq!(v.correct(&mut unrelated, 0.6), 0);
    }
}
