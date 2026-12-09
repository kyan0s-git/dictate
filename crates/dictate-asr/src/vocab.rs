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

/// An acronym or initialism the user wrote in capitals: "IAEA", "CO2",
/// "GDPR". Recognisers are often confidently wrong on these, so they are
/// corrected whatever the confidence.
fn is_acronym(term: &str) -> bool {
    let letters = term.chars().filter(|c| c.is_alphabetic()).count();
    !term.contains(' ')
        && letters >= 2
        && term
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(char::is_uppercase)
}

/// A term whose capitals matter beyond the first letter ("iPhone",
/// "McDonald", "IAEA"): a recognised word with the same letters is written
/// the user's way.
fn has_inner_capitals(term: &str) -> bool {
    term.split_whitespace()
        .any(|w| w.chars().skip(1).any(char::is_uppercase))
}

/// "I A E A", "I. A. E. A." or "i-a-e-a": an acronym read out letter by letter.
fn spelled_letters(cands: &[&str]) -> bool {
    cands.len() >= 2 && cands.iter().all(|c| key(c).chars().count() == 1)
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

    /// The user's own term with this exact spelling (ignoring case and
    /// punctuation): it is never "corrected" into another term.
    fn is_term(&self, cand: &str) -> bool {
        let k = key(cand);
        self.terms.iter().any(|(t, _)| key(t) == k)
    }

    /// Is `window` (already joined into `cand`) this acronym, said or
    /// written slightly wrong? Corrected whatever the confidence.
    fn acronym_fix(&self, window: &[Word], cand: &str, term: &str) -> bool {
        if !is_acronym(term) {
            return false;
        }
        let texts: Vec<&str> = window.iter().map(|w| w.text.as_str()).collect();
        let (a, b) = (key(cand), key(term));
        if spelled_letters(&texts) {
            return a == b;
        }
        if texts.len() != 1 || a == b {
            return false;
        }
        // One capitalised token, one letter off: "IEA" for "IAEA".
        let caps = texts[0]
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(char::is_uppercase);
        caps && b.chars().count() >= 3 && char_distance(&a, &b) == 1 && !self.is_term(cand)
    }

    /// Correct words with confidence below `max_conf`, and acronyms and
    /// capitalisation whatever the confidence. Returns replacements made.
    pub fn correct(&self, words: &mut Vec<Word>, max_conf: f32) -> usize {
        let mut fixes = 0;
        let mut i = 0;
        while i < words.len() {
            // An acronym read out letter by letter is taken whole.
            for (term, parts) in &self.terms {
                let n = if is_acronym(term) {
                    // Letters read out one by one fill up to one word each.
                    (1..=key(term).chars().count().min(words.len() - i))
                        .rev()
                        .find(|n| {
                            let t: Vec<&str> =
                                words[i..i + n].iter().map(|w| w.text.as_str()).collect();
                            *n == 1 || spelled_letters(&t)
                        })
                        .unwrap_or(1)
                } else {
                    parts.len()
                };
                if i + n > words.len() {
                    continue;
                }
                let window = &words[i..i + n];
                let cand = window
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let bare = cand.trim_end_matches(|c: char| c.is_ascii_punctuation());
                let recase = key(&cand) == key(term)
                    && bare != term.as_str()
                    && (has_inner_capitals(term) || is_acronym(term))
                    && (n == parts.len() || spelled_letters(&cand.split(' ').collect::<Vec<_>>()));
                let unsure = window.iter().any(|w| w.confidence <= max_conf);
                if !recase && !self.acronym_fix(window, &cand, term) && !unsure {
                    continue;
                }
                let texts: Vec<&str> = window.iter().map(|w| w.text.as_str()).collect();
                // "i. a. e. a." ends in a letter's dot, not a full stop.
                let trailing: String =
                    if spelled_letters(&texts) && texts.iter().all(|t| t.ends_with('.')) {
                        String::new()
                    } else {
                        let t: Vec<char> = cand
                            .chars()
                            .rev()
                            .take_while(|c| c.is_ascii_punctuation())
                            .collect();
                        t.into_iter().rev().collect()
                    };
                let exact = recase || (spelled_letters(&texts) && key(&cand) == key(term));
                if exact || self.acronym_fix(window, &cand, term) || self.matches(&cand, term) {
                    let mut w = window[0].clone();
                    w.text = format!("{term}{trailing}");
                    w.end_ms = window[n - 1].end_ms;
                    // A respelling keeps the recogniser's confidence; a guess
                    // is marked as one.
                    let sure = window.iter().map(|w| w.confidence).fold(0.0, f32::max);
                    w.confidence = if exact { sure } else { sure.min(0.7) };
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

    fn text(w: &[Word]) -> String {
        w.iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn acronyms_are_fixed_even_when_the_recogniser_is_sure() {
        let v = Vocabulary::new(["IAEA", "iPhone", "GDPR"]);
        let mut w = ws("the IEA inspectors said", 0.97);
        assert_eq!(v.correct(&mut w, 0.6), 1);
        assert_eq!(text(&w), "the IAEA inspectors said");

        let mut spelled = ws("the I A E A report.", 0.9);
        v.correct(&mut spelled, 0.6);
        assert_eq!(text(&spelled), "the IAEA report.");
        assert_eq!(spelled[1].start_ms, 100);
        assert_eq!(spelled[1].end_ms, 490);

        let mut dotted = ws("under i. a. e. a. rules", 0.9);
        v.correct(&mut dotted, 0.6);
        assert_eq!(text(&dotted), "under IAEA rules");

        let mut cased = ws("my iphone and the gdpr, iaea.", 0.95);
        assert_eq!(v.correct(&mut cased, 0.6), 3);
        assert_eq!(text(&cased), "my iPhone and the GDPR, IAEA.");
    }

    #[test]
    fn confident_ordinary_words_and_other_acronyms_are_left_alone() {
        let v = Vocabulary::new(["IAEA", "IEA"]);
        // Both are the user's terms: neither is turned into the other.
        let mut both = ws("the IEA and the IAEA", 0.97);
        assert_eq!(v.correct(&mut both, 0.6), 0);
        let v = Vocabulary::new(["IAEA"]);
        // A lowercase word one letter off is not an acronym.
        let mut idea = ws("an idea", 0.97);
        assert_eq!(v.correct(&mut idea, 0.6), 0);
        // Two-letter acronyms are too close to everything to guess at.
        let v = Vocabulary::new(["UN"]);
        let mut us = ws("the US said", 0.97);
        assert_eq!(v.correct(&mut us, 0.6), 0);
        // Single letters that do not spell the term stay.
        let v = Vocabulary::new(["IAEA"]);
        let mut grades = ws("grades A B C D", 0.97);
        assert_eq!(v.correct(&mut grades, 0.6), 0);
    }
}
