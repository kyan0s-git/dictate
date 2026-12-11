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

fn word_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Replace the phrase `find` in running text, as whole words ignoring case
/// and punctuation between them (for notes, which are plain text).
pub fn replace_in_text(text: &str, find: &str, replace: &str) -> (String, usize) {
    let mut doc = TranscriptDoc {
        segments: vec![Segment {
            id: 0,
            speaker: None,
            start_ms: 0,
            end_ms: 0,
            words: text.split(' ').map(|w| Word::new(w, 0, 0, 1.0)).collect(),
        }],
        ..Default::default()
    };
    let n = doc.replace_phrase(find, replace);
    if n == 0 {
        return (text.to_string(), 0);
    }
    (doc.segments[0].text(), n)
}

impl TranscriptDoc {
    /// Replace every occurrence of the phrase `find` (whole words, ignoring
    /// case and punctuation) with `replace`. A replaced phrase becomes one
    /// word spanning the same time and keeps the last word's trailing
    /// punctuation. Returns the number of replacements.
    pub fn replace_phrase(&mut self, find: &str, replace: &str) -> usize {
        let needle: Vec<String> = find
            .split_whitespace()
            .map(word_key)
            .filter(|k| !k.is_empty())
            .collect();
        let replace = replace.trim();
        if needle.is_empty() || replace.is_empty() {
            return 0;
        }
        let n = needle.len();
        let mut count = 0;
        for seg in &mut self.segments {
            let mut i = 0;
            while i + n <= seg.words.len() {
                let hit = seg.words[i..i + n]
                    .iter()
                    .zip(&needle)
                    .all(|(w, k)| word_key(&w.text) == *k);
                if !hit {
                    i += 1;
                    continue;
                }
                let last = &seg.words[i + n - 1].text;
                let trailing: String = {
                    let t: Vec<char> = last
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_punctuation() && *c != '\'')
                        .collect();
                    t.into_iter().rev().collect()
                };
                let leading: String = seg.words[i]
                    .text
                    .chars()
                    .take_while(|c| c.is_ascii_punctuation() && *c != '\'')
                    .collect();
                let mut w = seg.words[i].clone();
                w.text = format!("{leading}{replace}{trailing}");
                w.end_ms = seg.words[i + n - 1].end_ms;
                w.confidence = 1.0;
                seg.words.splice(i..i + n, std::iter::once(w));
                count += 1;
                i += 1;
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_are_replaced_as_whole_words_keeping_punctuation() {
        let words = |t: &str| {
            t.split(' ')
                .enumerate()
                .map(|(i, w)| Word::new(w, i as u64 * 100, i as u64 * 100 + 90, 0.9))
                .collect::<Vec<_>>()
        };
        let mut doc = TranscriptDoc {
            segments: vec![
                Segment {
                    id: 0,
                    speaker: None,
                    start_ms: 0,
                    end_ms: 900,
                    words: words("The IEA said (IEA) the idea, iea."),
                },
                Segment {
                    id: 1,
                    speaker: None,
                    start_ms: 1000,
                    end_ms: 1900,
                    words: words("ask doctor oak a for it"),
                },
            ],
            ..Default::default()
        };
        assert_eq!(doc.replace_phrase("IEA", "IAEA"), 3);
        assert_eq!(
            doc.segments[0].text(),
            "The IAEA said (IAEA) the idea, IAEA."
        );
        assert_eq!(doc.replace_phrase("doctor oak a for", "Dr. Okafor"), 1);
        assert_eq!(doc.segments[1].text(), "ask Dr. Okafor it");
        let w = &doc.segments[1].words[1];
        assert_eq!((w.start_ms, w.end_ms), (100, 490));
        assert_eq!(doc.replace_phrase("  ", "x"), 0);
        assert_eq!(
            replace_in_text("Ask the IEA, then the IEA's staff.", "iea", "IAEA"),
            ("Ask the IAEA, then the IEA's staff.".to_string(), 1)
        );
        assert_eq!(doc.replace_phrase("nothing here", "x"), 0);
    }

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

/// Whom a recording's notes centre on. Stored per session.
///
/// `focus` is the main speaker (worked out for the Lecture template, or
/// chosen by the user for any recording): the notes follow them, and other
/// speakers' short side remarks are left out. Speakers in `left_out` (a TV,
/// a conversation nearby) are kept in the transcript but never in the notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SpeakerRoles {
    #[serde(default, alias = "teacher")]
    pub focus: Option<u32>,
    /// The other speakers found when the focus was worked out.
    #[serde(default, alias = "classmates")]
    pub others: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<u32>,
    /// The user chose these; processing keeps them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_set: bool,
}

/// Another speaker's stretch of talk (their consecutive segments) at least
/// this long is a contribution (a presentation, an answer, a discussion),
/// not a side remark.
pub const SIDE_TALK_MAX_MS: u64 = 10_000;
/// Segments of the same speaker this close together are one stretch.
const SIDE_TALK_GAP_MS: u64 = 1_500;
/// A remark this much of which is over the main speaker is said to a
/// neighbour, not to the room.
const OVER_FOCUS_SHARE: f64 = 0.3;
/// A remark this soon after the main speaker asks something is an answer.
const ANSWER_WITHIN_MS: u64 = 3_000;
const QUESTION_WORDS: &[&str] = &[
    "what", "why", "how", "when", "where", "who", "which", "can", "could", "would", "should", "is",
    "are", "do", "does", "did", "will",
];

fn is_question(text: &str) -> bool {
    let first = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    text.contains('?') || QUESTION_WORDS.contains(&first.as_str())
}

impl SpeakerRoles {
    /// Default display name for `label`: "Main speaker" for the focus.
    pub fn default_name(&self, label: u32) -> Option<String> {
        (self.focus == Some(label)).then(|| "Main speaker".into())
    }

    pub fn is_left_out(&self, label: u32) -> bool {
        self.left_out.contains(&label)
    }

    /// True when nothing is prioritised: no focus and nobody left out.
    pub fn is_empty(&self) -> bool {
        self.focus.is_none() && self.left_out.is_empty()
    }

    /// Ids of the segments the notes leave out: everything said by a
    /// left-out speaker, and the other speakers' side remarks when there is
    /// a focus (see [`SpeakerRoles::side_talk`]).
    pub fn kept_out(&self, segments: &[Segment]) -> Vec<u32> {
        let mut out = self.side_talk(segments);
        out.extend(
            segments
                .iter()
                .filter(|s| s.speaker.is_some_and(|x| self.is_left_out(x.0)))
                .map(|s| s.id),
        );
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Ids of the segments that are side remarks: with a main speaker, another
    /// speaker's stretch of talk is content when it is long (at least
    /// [`SIDE_TALK_MAX_MS`]: presenting, answering at length, discussing),
    /// or when it is said in the main speaker's pause and is a question or
    /// an answer to their question. Other stretches — short remarks, and
    /// anything said over the main speaker — are side remarks. Without a
    /// focus there are none.
    pub fn side_talk(&self, segments: &[Segment]) -> Vec<u32> {
        let Some(focus) = self.focus else {
            return Vec::new();
        };
        let main: Vec<&Segment> = segments
            .iter()
            .filter(|s| s.speaker.is_some_and(|x| x.0 == focus))
            .collect();
        // Group each other speaker's consecutive segments into stretches.
        let mut order: Vec<&Segment> = segments.iter().collect();
        order.sort_by_key(|s| s.start_ms);
        let mut stretches: Vec<Vec<&Segment>> = Vec::new();
        let mut open: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        for s in order {
            let Some(sp) = s
                .speaker
                .map(|x| x.0)
                .filter(|x| *x != focus && !self.is_left_out(*x))
            else {
                continue;
            };
            match open.get(&sp).copied() {
                Some(i)
                    if stretches[i]
                        .last()
                        .is_some_and(|l| s.start_ms <= l.end_ms + SIDE_TALK_GAP_MS) =>
                {
                    stretches[i].push(s)
                }
                _ => {
                    open.insert(sp, stretches.len());
                    stretches.push(vec![s]);
                }
            }
        }
        let mut out = Vec::new();
        for st in stretches {
            let talk: u64 = st.iter().map(|s| s.end_ms.saturating_sub(s.start_ms)).sum();
            if talk >= SIDE_TALK_MAX_MS {
                continue;
            }
            let over: u64 = st
                .iter()
                .map(|s| {
                    main.iter()
                        .map(|t| {
                            t.end_ms
                                .min(s.end_ms)
                                .saturating_sub(t.start_ms.max(s.start_ms))
                        })
                        .sum::<u64>()
                })
                .sum();
            let in_pause = (over as f64) < OVER_FOCUS_SHARE * talk.max(1) as f64;
            let start = st.first().map_or(0, |s| s.start_ms);
            let answers = main
                .iter()
                .filter(|t| t.end_ms <= start + 500)
                .max_by_key(|t| t.end_ms)
                .is_some_and(|t| t.end_ms + ANSWER_WITHIN_MS >= start && is_question(&t.text()));
            let asks = st.iter().any(|s| is_question(&s.text()));
            if in_pause && (asks || answers) {
                continue;
            }
            out.extend(st.iter().map(|s| s.id));
        }
        out.sort_unstable();
        out
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;

    fn seg(id: u32, sp: u32, a: u64, z: u64, text: &str) -> Segment {
        Segment {
            id,
            speaker: Some(SpeakerId(sp)),
            start_ms: a,
            end_ms: z,
            words: text
                .split_whitespace()
                .map(|t| Word {
                    text: t.into(),
                    start_ms: a,
                    end_ms: z,
                    confidence: 1.0,
                    speaker: Some(SpeakerId(sp)),
                    overlap: false,
                })
                .collect(),
        }
    }

    #[test]
    fn short_remarks_are_side_talk_questions_and_presentations_are_not() {
        let mut roles = SpeakerRoles {
            focus: Some(0),
            others: vec![1, 2],
            ..Default::default()
        };
        assert!(roles.side_talk(&[]).is_empty());
        let segs = [
            seg(0, 0, 0, 20_000, "Today we look at enzymes."),
            seg(1, 1, 5_000, 7_000, "did you bring the charger"), // over the main speaker
            seg(2, 1, 21_000, 23_000, "lol same"),                // pause, not a question
            seg(3, 2, 24_000, 25_000, "Wait, page six?"),         // pause, question
            seg(4, 0, 26_000, 30_000, "Yes. Who knows what a catalyst is?"),
            seg(5, 1, 31_000, 32_500, "Something that speeds it up"), // answer
            // Speaker 2 presents: 3 segments, 14 s with short gaps.
            seg(6, 2, 50_000, 55_000, "Our group measured"),
            seg(7, 2, 55_800, 60_000, "the reaction rate"),
            seg(8, 2, 61_000, 64_000, "at three temperatures."),
            seg(9, 0, 64_500, 80_000, "Good, thank you."),
        ];
        assert_eq!(roles.side_talk(&segs), vec![1, 2]);
        assert_eq!(roles.kept_out(&segs), vec![1, 2]);
        // Leaving speaker 2 out drops all they said; their remarks no
        // longer count as side talk of their own.
        roles.left_out = vec![2];
        assert_eq!(roles.kept_out(&segs), vec![1, 2, 3, 6, 7, 8]);
        // No focus: no side remarks, only the left-out speaker.
        roles.focus = None;
        assert_eq!(roles.kept_out(&segs), vec![3, 6, 7, 8]);
    }

    #[test]
    fn roles_saved_by_earlier_versions_still_load() {
        let old: SpeakerRoles =
            serde_json::from_str(r#"{"teacher":1,"classmates":[0,2],"user_set":true}"#)
                .unwrap_or_default();
        assert_eq!(old.focus, Some(1));
        assert_eq!(old.others, vec![0, 2]);
        assert!(old.user_set && old.left_out.is_empty());
        assert_eq!(old.default_name(1).as_deref(), Some("Main speaker"));
        assert_eq!(old.default_name(0), None);
    }
}
