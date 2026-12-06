//! Small text utilities shared by grounding and the extractive summariser.

use std::collections::{HashMap, HashSet};

const STOP: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "if", "then", "so", "of", "to", "in", "on", "at", "for",
    "with", "by", "from", "as", "is", "are", "was", "were", "be", "been", "being", "it", "its",
    "this", "that", "these", "those", "i", "you", "he", "she", "we", "they", "me", "him", "her",
    "us", "them", "my", "your", "our", "their", "do", "does", "did", "have", "has", "had", "will",
    "would", "can", "could", "should", "may", "might", "must", "not", "no", "yes", "just", "about",
    "into", "over", "also", "very", "really", "there", "here", "what", "which", "who", "when",
    "where", "why", "how", "all", "any", "some", "um", "uh", "like", "okay", "ok", "right", "know",
    "think", "going", "gonna", "get", "got", "lot", "kind", "sort", "one",
];

pub fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '%')
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_matches('\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn content_words(s: &str) -> Vec<String> {
    tokens(s)
        .into_iter()
        .filter(|w| w.len() > 2 && !STOP.contains(&w.as_str()))
        .map(|w| stem(&w))
        .collect()
}

/// Very light suffix stripping, enough to match "decided"/"decide".
pub fn stem(w: &str) -> String {
    for suf in ["ings", "ing", "ied", "ies", "ed", "es", "s", "ly"] {
        if w.len() > suf.len() + 3 && w.ends_with(suf) {
            return w[..w.len() - suf.len()].to_string();
        }
    }
    w.to_string()
}

/// Numbers, percentages, years, times in a string.
pub fn numbers(s: &str) -> HashSet<String> {
    tokens(s)
        .into_iter()
        .filter(|t| t.chars().any(|c| c.is_ascii_digit()))
        .collect()
}

/// Capitalised words not at sentence start (rough proper-noun detector).
pub fn proper_nouns(s: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut sentence_start = true;
    for raw in s.split_whitespace() {
        let w = raw.trim_matches(|c: char| !c.is_alphanumeric());
        if !sentence_start
            && w.len() > 1
            && w.chars().next().is_some_and(char::is_uppercase)
            && w.chars().skip(1).any(char::is_lowercase)
        {
            out.insert(w.to_lowercase());
        }
        sentence_start = raw.ends_with(['.', '?', '!', ':']);
    }
    out
}

pub fn jaccard(a: &[String], b: &[String]) -> f32 {
    let sa: HashSet<&String> = a.iter().collect();
    let sb: HashSet<&String> = b.iter().collect();
    if sa.is_empty() && sb.is_empty() {
        return 1.0;
    }
    sa.intersection(&sb).count() as f32 / sa.union(&sb).count() as f32
}

/// TF-IDF vectors for a set of documents.
pub fn tfidf(docs: &[Vec<String>]) -> Vec<HashMap<String, f32>> {
    let n = docs.len() as f32;
    let mut df: HashMap<&str, f32> = HashMap::new();
    for d in docs {
        let uniq: HashSet<&str> = d.iter().map(String::as_str).collect();
        for w in uniq {
            *df.entry(w).or_default() += 1.0;
        }
    }
    docs.iter()
        .map(|d| {
            let mut tf: HashMap<String, f32> = HashMap::new();
            for w in d {
                *tf.entry(w.clone()).or_default() += 1.0;
            }
            for (w, v) in tf.iter_mut() {
                let idf = (n / df.get(w.as_str()).copied().unwrap_or(1.0)).ln() + 1.0;
                *v *= idf;
            }
            tf
        })
        .collect()
}

pub fn cosine(a: &HashMap<String, f32>, b: &HashMap<String, f32>) -> f32 {
    let dot: f32 = a.iter().filter_map(|(k, v)| b.get(k).map(|w| v * w)).sum();
    let na: f32 = a.values().map(|v| v * v).sum::<f32>().sqrt();
    let nb: f32 = b.values().map(|v| v * v).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// Rough token estimate for budgeting prompts (≈ 4 chars/token for English).
pub fn approx_tokens(s: &str) -> usize {
    s.len() / 4 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(
            content_words("We decided the budgets"),
            vec!["decid", "budget"]
        );
        assert!(numbers("Due on March 3, 25% done").contains("25%"));
        assert!(proper_nouns("We met Alice and Bob. Then left").contains("alice"));
    }
}
