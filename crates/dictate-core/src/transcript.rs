//! Transcript data model (SPEC §5.6, §7.3).

use serde::{Deserialize, Serialize};

/// Session-local speaker index. `0` is reserved for "You" (mic channel) in
/// channel-aware mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpeakerId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    /// Model confidence in [0, 1].
    pub confidence: f32,
    pub speaker: Option<SpeakerId>,
    /// True when another speaker was active at the same time.
    pub overlap: bool,
}

impl Word {
    pub fn new(text: impl Into<String>, start_ms: u64, end_ms: u64, confidence: f32) -> Self {
        Self {
            text: text.into(),
            start_ms,
            end_ms,
            confidence,
            speaker: None,
            overlap: false,
        }
    }

    pub fn mid_ms(&self) -> u64 {
        self.start_ms + (self.end_ms.saturating_sub(self.start_ms)) / 2
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// Stable within a transcript version; used for note citations.
    pub id: u32,
    pub speaker: Option<SpeakerId>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub words: Vec<Word>,
}

impl Segment {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for w in &self.words {
            if !out.is_empty() && !starts_with_closing_punct(&w.text) {
                out.push(' ');
            }
            out.push_str(&w.text);
        }
        out
    }

    pub fn avg_confidence(&self) -> f32 {
        if self.words.is_empty() {
            return 0.0;
        }
        self.words.iter().map(|w| w.confidence).sum::<f32>() / self.words.len() as f32
    }

    pub fn has_overlap(&self) -> bool {
        self.words.iter().any(|w| w.overlap)
    }
}

fn starts_with_closing_punct(s: &str) -> bool {
    s.starts_with(['.', ',', '!', '?', ';', ':', ')', '%']) || s.starts_with('\'')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptKind {
    Live,
    Final,
    Edited,
}

impl TranscriptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Final => "final",
            Self::Edited => "edited",
        }
    }
}

/// The serialised transcript stored (compressed, encrypted) per version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TranscriptDoc {
    pub language: Option<String>,
    pub model_ids: Vec<String>,
    pub segments: Vec<Segment>,
    /// Ranges (ms) where transcription failed and was skipped (SPEC §8.3).
    pub gaps: Vec<(u64, u64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_text_joins_punctuation() {
        let seg = Segment {
            id: 0,
            speaker: None,
            start_ms: 0,
            end_ms: 1,
            words: vec![
                Word::new("Hello", 0, 1, 1.0),
                Word::new(",", 1, 1, 1.0),
                Word::new("world", 1, 2, 0.5),
            ],
        };
        assert_eq!(seg.text(), "Hello, world");
        assert!((seg.avg_confidence() - 0.8333).abs() < 1e-3);
    }
}

/// Who is who in a lecture recording (lecture template, single channel):
/// the teacher, and the other speakers, taken to be classmates. Stored per
/// session; used for default speaker names and to keep side talk out of
/// lecture notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SpeakerRoles {
    pub teacher: u32,
    #[serde(default)]
    pub classmates: Vec<u32>,
}

impl SpeakerRoles {
    /// Default display name for `label`: "Teacher", or "Classmate N"
    /// numbered in label order.
    pub fn default_name(&self, label: u32) -> Option<String> {
        if label == self.teacher {
            return Some("Teacher".into());
        }
        let mut c = self.classmates.clone();
        c.sort_unstable();
        c.iter()
            .position(|&x| x == label)
            .map(|i| format!("Classmate {}", i + 1))
    }

    pub fn is_classmate(&self, label: u32) -> bool {
        self.classmates.contains(&label)
    }
}
