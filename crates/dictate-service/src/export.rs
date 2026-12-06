//! Exports (SPEC §8.4): Markdown (notes + transcript), plain text, SRT,
//! WebVTT and JSON. When the workspace policy asks for it, personal
//! identifiers are redacted in every export (SPEC §9.6).

use dictate_core::transcript::{Segment, TranscriptDoc};
use dictate_llm::NoteDoc;
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Markdown,
    Txt,
    Srt,
    Vtt,
    Json,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Txt => "txt",
            Self::Srt => "srt",
            Self::Vtt => "vtt",
            Self::Json => "json",
        }
    }
}

pub struct ExportInput<'a> {
    pub title: &'a str,
    pub doc: &'a TranscriptDoc,
    pub note: Option<&'a NoteDoc>,
    pub speaker_names: &'a HashMap<u32, String>,
    /// Two-channel recordings: speaker 0 is the local user.
    pub channel_aware: bool,
    pub redact: bool,
}

impl ExportInput<'_> {
    fn speaker(&self, s: &Segment) -> String {
        match s.speaker {
            Some(id) => self.speaker_names.get(&id.0).cloned().unwrap_or_else(|| {
                if self.channel_aware && id.0 == 0 {
                    "You".into()
                } else {
                    format!("Speaker {}", id.0 + 1)
                }
            }),
            None => "Speaker".into(),
        }
    }
    fn text(&self, s: &str) -> String {
        if self.redact {
            redact(s)
        } else {
            s.to_string()
        }
    }
}

pub fn export(fmt: Format, x: &ExportInput<'_>) -> String {
    match fmt {
        Format::Markdown => markdown(x),
        Format::Txt => txt(x),
        Format::Srt => subtitles(x, false),
        Format::Vtt => subtitles(x, true),
        Format::Json => json(x),
    }
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

fn sub_ts(ms: u64, vtt: bool) -> String {
    let sep = if vtt { '.' } else { ',' };
    format!(
        "{:02}:{:02}:{:02}{sep}{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

fn markdown(x: &ExportInput<'_>) -> String {
    let mut md = String::new();
    match x.note {
        Some(n) => {
            let starts: HashMap<u32, u64> =
                x.doc.segments.iter().map(|s| (s.id, s.start_ms)).collect();
            let body = n.to_markdown(&|id| starts.get(&id).copied());
            if n.title.is_none() {
                md.push_str(&format!("# {}\n\n", x.title));
            }
            md.push_str(&x.text(&body));
        }
        None => md.push_str(&format!("# {}\n\n", x.title)),
    }
    md.push_str("## Transcript\n\n");
    for s in &x.doc.segments {
        md.push_str(&format!(
            "**{}** _{}_  \n{}\n\n",
            x.speaker(s),
            clock(s.start_ms),
            x.text(&s.text())
        ));
    }
    md
}

fn txt(x: &ExportInput<'_>) -> String {
    let mut out = format!("{}\n\n", x.title);
    for s in &x.doc.segments {
        out.push_str(&format!(
            "[{}] {}: {}\n",
            clock(s.start_ms),
            x.speaker(s),
            x.text(&s.text())
        ));
    }
    out
}

/// Cues of at most ~7 s / 84 characters, split on word timings.
fn subtitles(x: &ExportInput<'_>, vtt: bool) -> String {
    let mut out = String::new();
    if vtt {
        out.push_str("WEBVTT\n\n");
    }
    let mut n = 0;
    for s in &x.doc.segments {
        let who = x.speaker(s);
        let mut cue: Vec<&dictate_core::Word> = Vec::new();
        let flush = |cue: &mut Vec<&dictate_core::Word>, out: &mut String, n: &mut usize| {
            let (Some(a), Some(b)) = (cue.first(), cue.last()) else {
                return;
            };
            *n += 1;
            let text: Vec<&str> = cue.iter().map(|w| w.text.as_str()).collect();
            let line = x.text(&text.join(" "));
            if !vtt {
                out.push_str(&format!("{n}\n"));
            }
            out.push_str(&format!(
                "{} --> {}\n",
                sub_ts(a.start_ms, vtt),
                sub_ts(b.end_ms.max(a.start_ms + 1), vtt)
            ));
            if vtt {
                out.push_str(&format!("<v {who}>{line}\n\n"));
            } else {
                out.push_str(&format!("{who}: {line}\n\n"));
            }
            cue.clear();
        };
        for w in &s.words {
            let len: usize = cue.iter().map(|w| w.text.len() + 1).sum();
            let span = cue
                .first()
                .map_or(0, |f| w.end_ms.saturating_sub(f.start_ms));
            if !cue.is_empty() && (span > 7_000 || len + w.text.len() > 84) {
                flush(&mut cue, &mut out, &mut n);
            }
            cue.push(w);
        }
        flush(&mut cue, &mut out, &mut n);
    }
    out
}

fn json(x: &ExportInput<'_>) -> String {
    let segs: Vec<serde_json::Value> = x
        .doc
        .segments
        .iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "speaker": x.speaker(s),
                "start_ms": s.start_ms,
                "end_ms": s.end_ms,
                "text": x.text(&s.text()),
                "words": if x.redact { serde_json::Value::Null } else { serde_json::to_value(&s.words).unwrap_or_default() },
            })
        })
        .collect();
    let v = serde_json::json!({
        "title": x.title,
        "language": x.doc.language,
        "models": x.doc.model_ids,
        "gaps_ms": x.doc.gaps,
        "notes": x.note,
        "segments": segs,
        "redacted": x.redact,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

struct Patterns {
    email: Regex,
    phone: Regex,
    ssn: Regex,
    card: Regex,
}

fn patterns() -> Option<&'static Patterns> {
    static P: OnceLock<Option<Patterns>> = OnceLock::new();
    P.get_or_init(|| {
        Some(Patterns {
            email: Regex::new(r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b").ok()?,
            ssn: Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").ok()?,
            card: Regex::new(r"\b(?:\d[ -]?){13,19}\b").ok()?,
            phone: Regex::new(r"(?:\+?\d{1,3}[ .-]?)?\(?\d{3}\)?[ .-]?\d{3}[ .-]?\d{4}\b").ok()?,
        })
    })
    .as_ref()
}

/// Pattern-based redaction of direct identifiers (emails, phone numbers,
/// US SSNs, card numbers). Names are not detected; this is documented as a
/// limitation in the compliance notes.
pub fn redact(s: &str) -> String {
    let Some(p) = patterns() else {
        return s.to_string();
    };
    let s = p.email.replace_all(s, "[email]");
    let s = p.ssn.replace_all(&s, "[id]");
    let s = p.card.replace_all(&s, "[number]");
    p.phone.replace_all(&s, "[phone]").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::{SpeakerId, Word};

    fn doc() -> TranscriptDoc {
        let w = |t: &str, a, b| Word::new(t, a, b, 0.9);
        TranscriptDoc {
            language: Some("en".into()),
            model_ids: vec!["m".into()],
            segments: vec![
                Segment {
                    id: 0,
                    speaker: Some(SpeakerId(0)),
                    start_ms: 0,
                    end_ms: 1200,
                    words: vec![w("Hello", 0, 500), w("everyone", 500, 1200)],
                },
                Segment {
                    id: 1,
                    speaker: Some(SpeakerId(1)),
                    start_ms: 61_000,
                    end_ms: 63_000,
                    words: vec![
                        w("mail", 61_000, 61_500),
                        w("jo@example.com", 61_500, 62_200),
                        w("or", 62_200, 62_400),
                        w("555-123-4567", 62_400, 63_000),
                    ],
                },
            ],
            gaps: vec![],
        }
    }

    #[test]
    fn formats() {
        let d = doc();
        let names: HashMap<u32, String> = [(1, "Jo".to_string())].into();
        let x = ExportInput {
            title: "Sync",
            doc: &d,
            note: None,
            speaker_names: &names,
            channel_aware: true,
            redact: false,
        };
        let srt = export(Format::Srt, &x);
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:01,200\nYou: Hello everyone"));
        assert!(export(Format::Vtt, &x).contains("00:01:01.000 --> 00:01:03.000\n<v Jo>mail"));
        assert!(export(Format::Txt, &x).contains("[01:01] Jo: mail jo@example.com"));
        assert!(export(Format::Markdown, &x).starts_with("# Sync"));
        let j: serde_json::Value =
            serde_json::from_str(&export(Format::Json, &x)).unwrap_or_default();
        assert_eq!(j["segments"][1]["speaker"], "Jo");

        let r = ExportInput { redact: true, ..x };
        let t = export(Format::Txt, &r);
        assert!(t.contains("[email]") && t.contains("[phone]"), "{t}");
        assert!(!t.contains("example.com"));
        assert!(export(Format::Json, &r).contains("\"words\": null"));
    }

    #[test]
    fn redaction_patterns() {
        assert_eq!(
            redact("SSN 123-45-6789 card 4111 1111 1111 1111"),
            "SSN [id] card [number]"
        );
        assert_eq!(redact("call (555) 123-4567"), "call [phone]");
        assert_eq!(redact("nothing here 2024"), "nothing here 2024");
    }
}
