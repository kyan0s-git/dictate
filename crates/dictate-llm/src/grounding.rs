//! Grounding check (SPEC §6.3 step 4): an item is "verified" only if its
//! content overlaps its cited segments and every number / proper noun in it
//! appears in those segments.

use crate::text::{content_words, numbers, proper_nouns};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundingResult {
    pub support: f32,
    pub entities_ok: bool,
    pub verified: bool,
}

pub fn check(item: &str, cited_text: &str, min_support: f32) -> GroundingResult {
    let iw = content_words(item);
    let src: std::collections::HashSet<String> = content_words(cited_text).into_iter().collect();
    let support = if iw.is_empty() {
        0.0
    } else {
        iw.iter().filter(|w| src.contains(*w)).count() as f32 / iw.len() as f32
    };
    let src_lower = cited_text.to_lowercase();
    let nums_ok = numbers(item).iter().all(|n| src_lower.contains(n.as_str()));
    let names_ok = proper_nouns(item)
        .iter()
        .all(|n| src_lower.contains(n.as_str()));
    let entities_ok = nums_ok && names_ok;
    GroundingResult {
        support,
        entities_ok,
        verified: entities_ok && support >= min_support,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_vs_invented() {
        let src = "Okay so we agreed that Maria will send the budget draft by Friday, about 20 percent lower.";
        assert!(check("Maria sends the budget draft by Friday", src, 0.5).verified);
        let bad = check(
            "Maria sends the budget draft by Friday, 35% lower",
            src,
            0.5,
        );
        assert!(!bad.verified && !bad.entities_ok);
        assert!(!check("John reviews hiring plan", src, 0.5).verified);
    }
}
