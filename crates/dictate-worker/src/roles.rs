//! Teacher vs classmates in a lecture recording (single channel, lecture
//! template).
//!
//! A laptop recording a class hears the teacher from across the room —
//! reverberant, quieter, talking most of the time in long turns — and the
//! classmates sitting next to it — louder (closer), in short remarks. The
//! teacher is the speaker with the most talk time. Diarization sometimes
//! splits a far, noisy teacher into two clusters; a cluster heard at the
//! teacher's level and talking in long turns is merged back into the
//! teacher. Everyone else is a classmate.

use dictate_align::SpeakerTurn;
use dictate_core::SpeakerRoles;
use std::collections::BTreeMap;

/// A cluster within this many dB of the teacher's level can be the teacher.
const SAME_LEVEL_DB: f32 = 3.0;
/// ... if its turns average at least this long (classmates' remarks are short).
const TEACHER_MEAN_TURN_MS: u64 = 5_000;
/// A speaker's turns this close together count as one turn: the diarizer
/// breaks turns at short pauses.
const SAME_TURN_GAP_MS: u64 = 1_500;

#[derive(Debug, Default, Clone, Copy)]
struct Talk {
    ms: u64,
    turns: u64,
    energy: f64,
    samples: u64,
}

impl Talk {
    fn level_db(&self) -> f32 {
        if self.samples == 0 {
            return -120.0;
        }
        (10.0 * (self.energy / self.samples as f64).max(1e-12).log10()) as f32
    }
    fn mean_turn_ms(&self) -> u64 {
        self.ms / self.turns.max(1)
    }
}

/// Roles, plus the clusters to merge into the teacher. `None` when there is
/// no speech.
pub fn lecture_roles(turns: &[SpeakerTurn], pcm: &[f32]) -> Option<(SpeakerRoles, Vec<u32>)> {
    let mut talk: BTreeMap<u32, Talk> = BTreeMap::new();
    let mut last_end: BTreeMap<u32, u64> = BTreeMap::new();
    let mut sorted: Vec<&SpeakerTurn> = turns.iter().collect();
    sorted.sort_by_key(|t| t.start_ms);
    for t in sorted {
        let e = talk.entry(t.speaker.0).or_default();
        e.ms += t.end_ms.saturating_sub(t.start_ms);
        let prev = last_end.insert(t.speaker.0, t.end_ms);
        if prev.is_none_or(|p| t.start_ms > p + SAME_TURN_GAP_MS) {
            e.turns += 1;
        }
        let a = ((t.start_ms * 16) as usize).min(pcm.len());
        let z = ((t.end_ms * 16) as usize).min(pcm.len());
        e.energy += pcm[a..z]
            .iter()
            .map(|s| f64::from(*s) * f64::from(*s))
            .sum::<f64>();
        e.samples += (z - a) as u64;
    }
    let (&teacher, t) = talk.iter().max_by_key(|(_, t)| t.ms)?;
    if t.ms == 0 {
        return None;
    }
    let t_level = t.level_db();
    let mut merge = Vec::new();
    let mut classmates = Vec::new();
    for (&s, x) in &talk {
        if s == teacher {
            continue;
        }
        if (x.level_db() - t_level).abs() <= SAME_LEVEL_DB
            && x.mean_turn_ms() >= TEACHER_MEAN_TURN_MS
        {
            merge.push(s);
        } else {
            classmates.push(s);
        }
    }
    for (s, x) in &talk {
        tracing::info!(
            speaker = s,
            talk_s = x.ms / 1000,
            turns = x.turns,
            mean_turn_ms = x.mean_turn_ms(),
            level_db = x.level_db(),
            "lecture speaker"
        );
    }
    tracing::info!(
        teacher,
        ?merge,
        ?classmates,
        teacher_level_db = t_level,
        "lecture roles"
    );
    Some((
        SpeakerRoles {
            teacher,
            classmates,
        },
        merge,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::SpeakerId;

    fn turn(a: u64, z: u64, s: u32) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: a,
            end_ms: z,
            speaker: SpeakerId(s),
            confidence: 1.0,
        }
    }

    /// 60 s; `loud` spans at amplitude 0.3, everything else at 0.05.
    fn pcm(loud: &[(u64, u64)]) -> Vec<f32> {
        let mut p = vec![0.05f32; 60 * 16_000];
        for &(a, z) in loud {
            p[(a * 16) as usize..(z * 16) as usize]
                .iter_mut()
                .for_each(|x| *x = 0.3);
        }
        p
    }

    #[test]
    fn far_teacher_and_near_classmates() {
        // Teacher talks 0–20 s and 25–50 s (quiet); classmates make short,
        // loud remarks.
        let turns = [
            turn(0, 20_000, 1),
            turn(20_000, 22_000, 0),
            turn(25_000, 50_000, 1),
            turn(51_000, 54_000, 2),
        ];
        let p = pcm(&[(20_000, 22_000), (51_000, 54_000)]);
        let (r, merge) = lecture_roles(&turns, &p).unwrap_or_default();
        assert_eq!(r.teacher, 1);
        assert_eq!(r.classmates, vec![0, 2]);
        assert!(merge.is_empty());
    }

    #[test]
    fn a_split_teacher_is_merged_back() {
        // Two clusters at the same level, both in long turns: one person.
        let turns = [
            turn(0, 20_000, 0),
            turn(20_000, 32_000, 1),
            turn(32_000, 50_000, 0),
            turn(51_000, 53_000, 2),
        ];
        let p = pcm(&[(51_000, 53_000)]);
        let (r, merge) = lecture_roles(&turns, &p).unwrap_or_default();
        assert_eq!(
            (r.teacher, r.classmates.clone(), merge),
            (0, vec![2], vec![1])
        );
    }

    #[test]
    fn no_speech_no_roles() {
        assert!(lecture_roles(&[], &[]).is_none());
    }
}
