//! Grounded map-reduce note generation (SPEC §6.3).

use crate::grounding;
use crate::prompts;
use crate::templates::Template;
use crate::text::{approx_tokens, content_words, jaccard};
use crate::{GenOptions, LlmEngine};
use dictate_core::transcript::Segment;
use dictate_core::{DictateError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteItem {
    pub text: String,
    /// Transcript segment ids supporting this item.
    pub citations: Vec<u32>,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteSection {
    pub key: String,
    pub title: String,
    pub items: Vec<NoteItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteDoc {
    pub template: String,
    pub title: Option<String>,
    pub summary: String,
    pub sections: Vec<NoteSection>,
    /// `llm:<model id>` or `extractive`.
    pub generator: String,
    /// Items dropped by the grounding check (kept for transparency/debug counts).
    pub dropped_unsupported: usize,
    /// Summary sentences dropped because the verified notes and their cited
    /// transcript did not support them.
    #[serde(default)]
    pub summary_dropped: usize,
}

#[derive(Debug, Deserialize)]
struct MapOut {
    #[serde(default)]
    items: Vec<MapItem>,
}

#[derive(Debug, Deserialize)]
struct MapItem {
    section: String,
    text: String,
    #[serde(default)]
    cite: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct SummaryOut {
    summary: String,
    #[serde(default)]
    title: Option<String>,
}

/// Extract the first balanced JSON object from model output.
pub fn extract_json(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in s[start..].char_indices() {
        if in_str {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..start + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Split segments into windows that fit the model's context budget.
pub fn windows(segments: &[Segment], budget_tokens: usize) -> Vec<&[Segment]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (i, s) in segments.iter().enumerate() {
        let t = approx_tokens(&s.text()) + 6;
        if used + t > budget_tokens && i > start {
            out.push(&segments[start..i]);
            start = i;
            used = 0;
        }
        used += t;
    }
    if start < segments.len() {
        out.push(&segments[start..]);
    }
    out
}

pub struct NotesInput<'a> {
    pub segments: &'a [Segment],
    pub template: &'a Template,
    pub speaker_name: &'a dyn Fn(Option<u32>) -> String,
}

/// Generate notes with an LLM; on any LLM failure the caller should fall back
/// to [`crate::extractive::notes`].
pub fn generate_notes(
    llm: &mut dyn LlmEngine,
    input: &NotesInput<'_>,
    mut progress: impl FnMut(usize, usize),
) -> Result<NoteDoc> {
    let seg_text: HashMap<u32, String> = input.segments.iter().map(|s| (s.id, s.text())).collect();
    // Leave room for instructions and output.
    let budget = llm.context_tokens().saturating_sub(1500).clamp(500, 6000);
    let wins = windows(input.segments, budget);
    let total = wins.len() + 1;
    let grammar = prompts::map_grammar(input.template);
    let mut raw: Vec<MapItem> = Vec::new();
    for (i, w) in wins.iter().enumerate() {
        let block = prompts::render_segments(w, input.speaker_name);
        let user = prompts::map_prompt(input.template, &block);
        let opts = GenOptions {
            max_tokens: 900,
            temperature: 0.1,
            grammar: Some(grammar.clone()),
        };
        let out = llm.generate(prompts::SYSTEM, &user, &opts)?;
        let json = extract_json(&out)
            .ok_or_else(|| DictateError::Inference("model output had no JSON".into()))?;
        let parsed: MapOut = serde_json::from_str(json)
            .map_err(|e| DictateError::Inference(format!("bad JSON from model: {e}")))?;
        let valid_ids: std::collections::HashSet<u32> = w.iter().map(|s| s.id).collect();
        raw.extend(parsed.items.into_iter().map(|mut it| {
            it.cite.retain(|c| valid_ids.contains(c));
            it
        }));
        progress(i + 1, total);
    }

    let (sections, dropped) = reduce(input.template, raw, &seg_text);

    // Summary from merged, verified items only.
    let mut merged = String::new();
    let mut evidence = String::new();
    for s in &sections {
        for it in s.items.iter().filter(|i| i.verified) {
            merged.push_str(&format!("- [{}] {}\n", s.title, it.text));
            evidence.push_str(&it.text);
            evidence.push('\n');
            for c in &it.citations {
                if let Some(t) = seg_text.get(c) {
                    evidence.push_str(t);
                    evidence.push('\n');
                }
            }
        }
    }
    let (summary, title) = if merged.is_empty() {
        (String::from("No notable content was found."), None)
    } else {
        let opts = GenOptions {
            max_tokens: 300,
            temperature: 0.2,
            grammar: Some(prompts::SUMMARY_GRAMMAR.into()),
        };
        let out = llm.generate(
            prompts::SYSTEM,
            &prompts::summary_prompt(input.template, &merged),
            &opts,
        )?;
        match extract_json(&out).and_then(|j| serde_json::from_str::<SummaryOut>(j).ok()) {
            Some(s) => (s.summary, s.title),
            None => (out.trim().to_string(), None),
        }
    };
    let (summary, summary_dropped) = if merged.is_empty() {
        (summary, 0)
    } else {
        ground_summary(&summary, &evidence, &sections)
    };
    let title = title.filter(|t| grounding::check(t, &evidence, 0.0).entities_ok);
    progress(total, total);
    Ok(NoteDoc {
        template: input.template.id.clone(),
        title,
        summary,
        sections,
        generator: format!("llm:{}", llm.id()),
        dropped_unsupported: dropped,
        summary_dropped,
    })
}

/// Minimum share of a summary sentence's content words found in the
/// evidence. Lower than for items: a summary paraphrases and connects.
const SUMMARY_MIN_SUPPORT: f32 = 0.4;

/// Keep only summary sentences whose names and numbers appear in the
/// evidence (verified items plus their cited segments) and whose content
/// mostly does. If none survive, fall back to the first verified items.
/// Returns (summary, sentences dropped).
fn ground_summary(summary: &str, evidence: &str, sections: &[NoteSection]) -> (String, usize) {
    let mut kept = Vec::new();
    let mut dropped = 0;
    for s in split_sentences(summary) {
        let g = grounding::check(s, evidence, SUMMARY_MIN_SUPPORT);
        if g.verified {
            kept.push(s);
        } else {
            tracing::debug!(
                support = g.support,
                entities_ok = g.entities_ok,
                "summary sentence unsupported"
            );
            dropped += 1;
        }
    }
    if !kept.is_empty() {
        return (kept.join(" "), dropped);
    }
    let fallback: Vec<String> = sections
        .iter()
        .flat_map(|s| s.items.iter().filter(|i| i.verified))
        .take(2)
        .map(|i| {
            let t = i.text.trim_end_matches(['.', ';']);
            format!("{t}.")
        })
        .collect();
    (fallback.join(" "), dropped)
}

/// Sentences, split after ., ! or ? followed by whitespace.
fn split_sentences(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b = s.as_bytes();
    for i in 0..b.len() {
        if matches!(b[i], b'.' | b'!' | b'?') && b.get(i + 1).is_some_and(u8::is_ascii_whitespace) {
            out.push(s[start..=i].trim());
            start = i + 1;
        }
    }
    let rest = s[start..].trim();
    if !rest.is_empty() {
        out.push(rest);
    }
    out.retain(|x| !x.is_empty());
    out
}

fn reduce(
    template: &Template,
    raw: Vec<MapItem>,
    seg_text: &HashMap<u32, String>,
) -> (Vec<NoteSection>, usize) {
    let mut dropped = 0;
    let mut sections: Vec<NoteSection> = template
        .sections
        .iter()
        .map(|s| NoteSection {
            key: s.key.clone(),
            title: s.title.clone(),
            items: Vec::new(),
        })
        .collect();
    for it in raw {
        let Some(sec) = sections.iter_mut().find(|s| s.key == it.section) else {
            dropped += 1;
            continue;
        };
        let text = it.text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let cited: String = it
            .cite
            .iter()
            .filter_map(|c| seg_text.get(c))
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let g = grounding::check(&text, &cited, 0.5);
        if it.cite.is_empty() || (!g.entities_ok && g.support < 0.25) {
            dropped += 1; // clearly unsupported: drop
            continue;
        }
        // De-duplicate near-identical items across windows.
        let cw = content_words(&text);
        if let Some(existing) = sec
            .items
            .iter_mut()
            .find(|e| jaccard(&content_words(&e.text), &cw) >= 0.6)
        {
            for c in it.cite {
                if !existing.citations.contains(&c) {
                    existing.citations.push(c);
                }
            }
            continue;
        }
        sec.items.push(NoteItem {
            text,
            citations: it.cite,
            verified: g.verified,
        });
    }
    for s in &mut sections {
        for i in &mut s.items {
            i.citations.sort_unstable();
        }
    }
    (sections, dropped)
}

impl NoteDoc {
    pub fn to_markdown(&self, seg_start_ms: &dyn Fn(u32) -> Option<u64>) -> String {
        let mut md = String::new();
        if let Some(t) = &self.title {
            md.push_str(&format!("# {t}\n\n"));
        }
        md.push_str(&format!("{}\n\n", self.summary));
        for s in self.sections.iter().filter(|s| !s.items.is_empty()) {
            md.push_str(&format!("## {}\n\n", s.title));
            for it in &s.items {
                let ts = it
                    .citations
                    .first()
                    .and_then(|c| seg_start_ms(*c))
                    .map(|ms| format!(" _({:02}:{:02})_", ms / 60_000, (ms / 1000) % 60))
                    .unwrap_or_default();
                let flag = if it.verified {
                    ""
                } else {
                    " ⚠︎ unverified"
                };
                md.push_str(&format!("- {}{ts}{flag}\n", it.text));
            }
            md.push('\n');
        }
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::transcript::Word;
    use dictate_core::SpeakerId;

    struct FakeLlm {
        responses: Vec<String>,
    }

    impl LlmEngine for FakeLlm {
        fn id(&self) -> &str {
            "fake"
        }
        fn context_tokens(&self) -> usize {
            4096
        }
        fn generate(&mut self, _s: &str, _u: &str, _o: &GenOptions) -> Result<String> {
            Ok(if self.responses.is_empty() {
                String::new()
            } else {
                self.responses.remove(0)
            })
        }
    }

    fn seg(id: u32, text: &str) -> Segment {
        let words = text
            .split_whitespace()
            .map(|w| Word::new(w, 0, 1, 0.9))
            .collect();
        Segment {
            id,
            speaker: Some(SpeakerId(1)),
            start_ms: u64::from(id) * 1000,
            end_ms: u64::from(id) * 1000 + 900,
            words,
        }
    }

    #[test]
    fn map_reduce_with_grounding() -> Result<()> {
        let segs = vec![
            seg(0, "We agreed to ship the beta on Friday."),
            seg(1, "Maria will update the onboarding docs."),
        ];
        let mut llm = FakeLlm {
            responses: vec![
                r#"Sure! {"items":[
                    {"section":"decisions","text":"Ship the beta on Friday","cite":[0]},
                    {"section":"decisions","text":"Ship beta Friday","cite":[0]},
                    {"section":"actions","text":"Maria — update onboarding docs","cite":[1]},
                    {"section":"actions","text":"Tom will hire 3 engineers","cite":[1]},
                    {"section":"bogus","text":"x","cite":[0]},
                    {"section":"risks","text":"Ship the beta","cite":[99]}
                ]}"#
                .into(),
                r#"{"summary":"The team agreed to ship the beta on Friday.","title":"Beta launch"}"#.into(),
            ],
        };
        let t = Template::builtin("meeting").ok_or_else(|| DictateError::NotFound("t".into()))?;
        let names = |_: Option<u32>| "Speaker".to_string();
        let doc = generate_notes(
            &mut llm,
            &NotesInput {
                segments: &segs,
                template: &t,
                speaker_name: &names,
            },
            |_, _| {},
        )?;
        let decisions = &doc
            .sections
            .iter()
            .find(|s| s.key == "decisions")
            .map(|s| s.items.clone())
            .unwrap_or_default();
        assert_eq!(decisions.len(), 1, "duplicates merged");
        assert!(decisions[0].verified);
        let actions = doc
            .sections
            .iter()
            .find(|s| s.key == "actions")
            .map(|s| s.items.clone())
            .unwrap_or_default();
        assert_eq!(actions.len(), 1, "invented item dropped");
        assert_eq!(doc.dropped_unsupported, 3);
        assert_eq!(doc.title.as_deref(), Some("Beta launch"));
        assert_eq!(doc.summary, "The team agreed to ship the beta on Friday.");
        assert_eq!(doc.summary_dropped, 0);
        assert!(doc.to_markdown(&|_| Some(61_000)).contains("(01:01)"));
        Ok(())
    }

    #[test]
    fn summary_sentences_must_be_grounded() {
        let sections = vec![NoteSection {
            key: "decisions".into(),
            title: "Decisions".into(),
            items: vec![NoteItem {
                text: "Ship the beta on Friday".into(),
                citations: vec![0],
                verified: true,
            }],
        }];
        let ev = "Ship the beta on Friday\nWe agreed to ship the beta on Friday.";
        let (s, d) = ground_summary(
            "The team agreed to ship the beta on Friday. Revenue grew 40% under Tom. The launch was well received by customers overall.",
            ev,
            &sections,
        );
        assert_eq!(s, "The team agreed to ship the beta on Friday.");
        assert_eq!(d, 2);
        // Nothing survives: fall back to the verified items.
        let (s, d) = ground_summary("Revenue grew 40%.", ev, &sections);
        assert_eq!((s.as_str(), d), ("Ship the beta on Friday.", 1));
        assert_eq!(
            split_sentences("A b. C d? e 3.5 f"),
            vec!["A b.", "C d?", "e 3.5 f"]
        );
    }

    #[test]
    fn json_extraction() {
        assert_eq!(extract_json("x {\"a\":\"}\"} y"), Some("{\"a\":\"}\"}"));
        assert_eq!(extract_json("none"), None);
    }
}
