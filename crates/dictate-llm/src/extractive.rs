//! No-LLM fallback notes (SPEC §6.3): TextRank over TF-IDF sentence vectors,
//! keyword extraction, and rule-based detection of action items, decisions,
//! questions and definitions. Fast, and cannot invent content.

use crate::notes::{NoteDoc, NoteItem, NoteSection};
use crate::templates::Template;
use crate::text::{content_words, cosine, tfidf};
use dictate_core::transcript::Segment;
use std::collections::HashMap;

struct Sentence {
    text: String,
    seg: u32,
}

fn sentences(segments: &[Segment]) -> Vec<Sentence> {
    let mut out = Vec::new();
    for s in segments {
        let text = s.text();
        let mut cur = String::new();
        for ch in text.chars() {
            cur.push(ch);
            if matches!(ch, '.' | '?' | '!') {
                let t = cur.trim().to_string();
                if t.split_whitespace().count() >= 3 {
                    out.push(Sentence { text: t, seg: s.id });
                }
                cur.clear();
            }
        }
        let t = cur.trim().to_string();
        if t.split_whitespace().count() >= 3 {
            out.push(Sentence { text: t, seg: s.id });
        }
    }
    out
}

/// PageRank over the sentence similarity graph.
fn textrank(vecs: &[HashMap<String, f32>]) -> Vec<f32> {
    let n = vecs.len();
    if n == 0 {
        return Vec::new();
    }
    let mut w = vec![0.0f32; n * n];
    for i in 0..n {
        for j in (i + 1)..n {
            let s = cosine(&vecs[i], &vecs[j]);
            w[i * n + j] = s;
            w[j * n + i] = s;
        }
    }
    let out_sum: Vec<f32> = (0..n).map(|i| w[i * n..(i + 1) * n].iter().sum()).collect();
    let mut r = vec![1.0 / n as f32; n];
    for _ in 0..30 {
        let mut next = vec![0.15 / n as f32; n];
        for j in 0..n {
            if out_sum[j] == 0.0 {
                continue;
            }
            for i in 0..n {
                next[i] += 0.85 * r[j] * w[j * n + i] / out_sum[j];
            }
        }
        r = next;
    }
    r
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn is_action(s: &str) -> bool {
    let l = lower(s);
    [
        "i'll ",
        "i will ",
        "we'll ",
        "we will ",
        "can you ",
        "could you ",
        "please ",
        "make sure ",
        "action item",
        "follow up",
        "by friday",
        "by monday",
        "by tomorrow",
        "by next week",
        "due ",
        "deadline",
        "assignment",
        "homework",
        "read chapter",
    ]
    .iter()
    .any(|p| l.contains(p))
}

fn is_decision(s: &str) -> bool {
    let l = lower(s);
    [
        "we decided",
        "we agreed",
        "agreed to",
        "let's go with",
        "decision is",
        "we'll go with",
        "final answer",
        "approved",
    ]
    .iter()
    .any(|p| l.contains(p))
}

fn is_definition(s: &str) -> bool {
    let l = lower(s);
    [
        " is defined as ",
        " refers to ",
        " means ",
        " is called ",
        " are called ",
        " stands for ",
    ]
    .iter()
    .any(|p| l.contains(p))
}

fn is_exam(s: &str) -> bool {
    let l = lower(s);
    [
        "on the exam",
        "on the test",
        "will be tested",
        "important to remember",
        "make sure you know",
        "key point",
        "remember that",
    ]
    .iter()
    .any(|p| l.contains(p))
}

fn is_risk(s: &str) -> bool {
    let l = lower(s);
    [
        "risk", "blocker", "blocked", "concern", "worried", "problem", "issue", "hazard", "unsafe",
    ]
    .iter()
    .any(|p| l.contains(p))
}

pub fn notes(segments: &[Segment], template: &Template, top_k: usize) -> NoteDoc {
    let sents = sentences(segments);
    let docs: Vec<Vec<String>> = sents.iter().map(|s| content_words(&s.text)).collect();
    let vecs = tfidf(&docs);
    let rank = textrank(&vecs);
    let mut order: Vec<usize> = (0..sents.len()).collect();
    order.sort_by(|a, b| rank[*b].total_cmp(&rank[*a]));
    let mut top: Vec<usize> = order.iter().copied().take(top_k).collect();
    top.sort_unstable();

    let item = |i: usize| NoteItem {
        text: sents[i].text.clone(),
        citations: vec![sents[i].seg],
        verified: true,
    };
    let pick = |f: &dyn Fn(&str) -> bool| -> Vec<NoteItem> {
        (0..sents.len())
            .filter(|&i| f(&sents[i].text))
            .take(top_k)
            .map(item)
            .collect()
    };

    let mut sections = Vec::new();
    for spec in &template.sections {
        let items = match spec.key.as_str() {
            "actions" => pick(&is_action),
            "decisions" => pick(&is_decision),
            "concepts" => pick(&is_definition),
            "exam" => pick(&is_exam),
            "risks" | "blockers" | "concerns" | "objections" => pick(&is_risk),
            "questions" => pick(&|s: &str| s.trim_end().ends_with('?')),
            "key_points" | "findings" | "updates" | "needs" => {
                top.iter().map(|&i| item(i)).collect()
            }
            _ => Vec::new(),
        };
        sections.push(NoteSection {
            key: spec.key.clone(),
            title: spec.title.clone(),
            items,
        });
    }
    let summary = order.iter().take(3).copied().collect::<Vec<_>>();
    let mut summary_idx = summary;
    summary_idx.sort_unstable();
    let summary = summary_idx
        .iter()
        .map(|&i| sents[i].text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    NoteDoc {
        template: template.id.clone(),
        title: keywords(segments, 3).first().map(|k| capitalize(k)),
        summary: if summary.is_empty() {
            "No notable content was found.".into()
        } else {
            summary
        },
        sections,
        generator: "extractive".into(),
        dropped_unsupported: 0,
        summary_dropped: 0,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Top keywords by TF-IDF mass across segments.
pub fn keywords(segments: &[Segment], k: usize) -> Vec<String> {
    let docs: Vec<Vec<String>> = segments.iter().map(|s| content_words(&s.text())).collect();
    let mut score: HashMap<String, f32> = HashMap::new();
    for v in tfidf(&docs) {
        for (w, x) in v {
            *score.entry(w).or_default() += x;
        }
    }
    let mut v: Vec<_> = score.into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().take(k).map(|(w, _)| w).collect()
}

/// Flashcards from definitions ("X is defined as Y" → Q: What is X? A: Y).
pub fn flashcards(segments: &[Segment]) -> Vec<(String, String, u32)> {
    let mut out = Vec::new();
    for s in sentences(segments) {
        let l = s.text.to_lowercase();
        for pat in [" is defined as ", " refers to ", " means ", " stands for "] {
            if let Some(pos) = l.find(pat) {
                let term = s.text[..pos].trim();
                let term = term.rsplit([',', ';']).next().unwrap_or(term).trim();
                let term = term
                    .strip_prefix("So ")
                    .or_else(|| term.strip_prefix("so "))
                    .unwrap_or(term);
                let def = s.text[pos + pat.len()..].trim().trim_end_matches('.');
                if !term.is_empty() && term.split_whitespace().count() <= 5 && !def.is_empty() {
                    out.push((
                        format!(
                            "What {} {}?",
                            if pat.contains("stands") { "does" } else { "is" },
                            term.trim()
                        ),
                        def.to_string(),
                        s.seg,
                    ));
                }
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::transcript::Word;

    fn seg(id: u32, text: &str) -> Segment {
        Segment {
            id,
            speaker: None,
            start_ms: 0,
            end_ms: 1,
            words: text
                .split_whitespace()
                .map(|w| Word::new(w, 0, 1, 0.9))
                .collect(),
        }
    }

    #[test]
    fn extractive_lecture() {
        let segs = vec![
            seg(0, "Photosynthesis is defined as the process plants use to turn light into chemical energy."),
            seg(1, "Chlorophyll absorbs light energy in the chloroplast. This light energy drives photosynthesis."),
            seg(2, "This will be on the exam, so remember the light reactions."),
            seg(3, "Please read chapter four by Friday. Any questions about chlorophyll?"),
        ];
        let t = Template::builtin("lecture").unwrap_or_else(|| Template {
            id: "x".into(),
            name: "x".into(),
            sections: vec![],
        });
        let doc = notes(&segs, &t, 3);
        let get = |k: &str| {
            doc.sections
                .iter()
                .find(|s| s.key == k)
                .map(|s| s.items.len())
                .unwrap_or(0)
        };
        assert_eq!(get("concepts"), 1);
        assert_eq!(get("exam"), 1);
        assert_eq!(get("actions"), 1);
        assert_eq!(get("questions"), 1);
        assert!(!doc.summary.is_empty());
        let cards = flashcards(&segs);
        assert_eq!(cards[0].0, "What is Photosynthesis?");
    }
}
