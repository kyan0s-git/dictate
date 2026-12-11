//! The main speaker of a lecture or talk (single channel, Lecture template),
//! told from people near the computer. Described here for a class, the
//! case it was tuned on: the teacher is the main speaker (`focus`), and
//! classmates are the others.
//!
//! A laptop recording a class hears the teacher from across the room —
//! reverberant, quieter, talking most of the time in long turns — and the
//! classmates sitting next to it — louder (closer), in short remarks. The
//! teacher is the speaker with the most talk time. Diarization sometimes
//! splits a far, noisy teacher into two clusters; a cluster whose voice is
//! close to the teacher's and that talks in long turns is merged back into
//! the teacher. Everyone else is a classmate.
//!
//! Level is deliberately not used to merge: a teacher who walks over to the
//! laptop is as loud as the classmates there, and with level in the rule
//! classmates were merged into the teacher. Nor does talk time decide who
//! is content: a classmate presenting or answering at length is kept in the
//! notes (see `SpeakerRoles::side_talk`), so a wrong guess of the teacher
//! (group work where a student talks most) costs names, not content, and
//! the user can correct it.
//!
//! The diarizer does not always give a classmate a turn of their own: a
//! remark made between two stretches of the teacher, or over them, can end
//! up inside a teacher turn. [`find_classmates`] looks inside the teacher's
//! turns for stretches that are clearly louder than the teacher and do not
//! sound like them, and gives those to a classmate.

use dictate_align::SpeakerTurn;
use dictate_core::{Result, SpeakerId, SpeakerRoles};
use dictate_diar::Embedder;
use std::collections::BTreeMap;

/// A cluster whose voice is this close (cosine distance between mean
/// embeddings) to the teacher's is the teacher split in two... On dev
/// classrooms a split teacher measured 0.46 and other people 0.515–0.98.
const SAME_VOICE_DIST: f32 = 0.5;
/// ... if its turns average at least this long (classmates' remarks are short).
const TEACHER_MEAN_TURN_MS: u64 = 5_000;
/// A speaker's turns this close together count as one turn: the diarizer
/// breaks turns at short pauses.
const SAME_TURN_GAP_MS: u64 = 1_500;

// Looking for classmates inside the teacher's turns. Chosen on synthetic
// dev classrooms (different speakers and seeds from the eval set); see
// docs/BENCHMARKS.md.
/// Scan window and hop.
const SCAN_WIN_MS: u64 = 1_500;
const SCAN_HOP_MS: u64 = 500;
/// A window is a candidate when it is this much louder than the teacher's
/// median window...
const CAND_LOUDER_DB: f32 = 4.0;
/// ... and at least this far (cosine distance) from the teacher's voice, or
/// nearer a known classmate than the teacher.
const CAND_DIST: f32 = 0.5;
/// A run of candidate windows is a classmate when, on average, it is this
/// far from the teacher and this much louder (or nearer a classmate).
const RUN_DIST: f32 = 0.6;
const RUN_LOUDER_DB: f32 = 5.0;
/// Windows for a speaker's reference voice, and how many at most.
const CENTROID_WIN_MS: u64 = 3_000;
const MAX_CENTROID_WINDOWS: usize = 60;
/// A found remark joins a classmate whose voice is at most this far away;
/// otherwise it starts a new classmate.
const SAME_CLASSMATE_DIST: f32 = 0.6;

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

/// Roles, plus the clusters to merge into the teacher (only with an
/// embedder to compare voices). `None` when there is no speech.
pub fn lecture_roles(
    turns: &[SpeakerTurn],
    pcm: &[f32],
    mut emb: Option<&mut dyn Embedder>,
) -> Result<Option<(SpeakerRoles, Vec<u32>)>> {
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
    let Some((&teacher, t)) = talk.iter().max_by_key(|(_, t)| t.ms) else {
        return Ok(None);
    };
    if t.ms == 0 {
        return Ok(None);
    }
    let t_level = t.level_db();
    let t_voice = match emb.as_deref_mut() {
        Some(e) => centroid(turns, teacher, pcm, e)?,
        None => None,
    };
    let mut merge = Vec::new();
    let mut classmates = Vec::new();
    for (&s, x) in &talk {
        if s == teacher {
            continue;
        }
        let same_voice = match (emb.as_deref_mut(), &t_voice) {
            (Some(e), Some(tv)) if x.mean_turn_ms() >= TEACHER_MEAN_TURN_MS => {
                centroid(turns, s, pcm, e)?.is_some_and(|v| cos_dist(&v, tv) < SAME_VOICE_DIST)
            }
            _ => false,
        };
        if same_voice {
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
    Ok(Some((
        SpeakerRoles {
            focus: Some(teacher),
            others: classmates,
            ..Default::default()
        },
        merge,
    )))
}

fn level_db(pcm: &[f32], s: u64, z: u64) -> f32 {
    let x = &pcm[((s * 16) as usize).min(pcm.len())..((z * 16) as usize).min(pcm.len())];
    if x.is_empty() {
        return -120.0;
    }
    let e = x.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>() / x.len() as f64;
    (10.0 * e.max(1e-12).log10()) as f32
}

fn unit(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    v.iter_mut().for_each(|x| *x /= n);
    v
}

fn cos_dist(a: &[f32], b: &[f32]) -> f32 {
    1.0 - a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>()
}

/// Mean voice of `label` from up to [`MAX_CENTROID_WINDOWS`] windows of its
/// turns, evenly spread.
fn centroid(
    turns: &[SpeakerTurn],
    label: u32,
    pcm: &[f32],
    emb: &mut dyn Embedder,
) -> Result<Option<Vec<f32>>> {
    let mut wins = Vec::new();
    for t in turns.iter().filter(|t| t.speaker.0 == label) {
        let mut s = t.start_ms;
        while s < t.end_ms {
            let z = (s + CENTROID_WIN_MS).min(t.end_ms);
            if z - s >= 1_000 {
                wins.push((s, z));
            }
            s += CENTROID_WIN_MS;
        }
    }
    if wins.is_empty() {
        return Ok(None);
    }
    let step = wins.len().div_ceil(MAX_CENTROID_WINDOWS);
    let mut sum: Vec<f32> = Vec::new();
    for &(s, z) in wins.iter().step_by(step) {
        let v = unit(emb.embed(&pcm[(s * 16) as usize..((z * 16) as usize).min(pcm.len())])?);
        if sum.is_empty() {
            sum = vec![0.0; v.len()];
        }
        sum.iter_mut().zip(&v).for_each(|(a, b)| *a += b);
    }
    Ok(Some(unit(sum)))
}

struct Window {
    start_ms: u64,
    end_ms: u64,
    louder_db: f32,
    to_teacher: f32,
    /// Distance to the nearest known classmate (2.0 when there is none).
    to_classmate: f32,
    voice: Vec<f32>,
}

/// Give classmates the stretches of the teacher's turns that are clearly
/// theirs (see the module docs). Changes `turns` (teacher turns are split
/// around each stretch) and adds any new classmate to `roles`. Returns the
/// number of stretches found.
pub fn find_classmates(
    turns: &mut Vec<SpeakerTurn>,
    roles: &mut SpeakerRoles,
    pcm: &[f32],
    emb: &mut dyn Embedder,
) -> Result<usize> {
    let Some(teacher) = roles.focus else {
        return Ok(0);
    };
    let Some(t_voice) = centroid(turns, teacher, pcm, emb)? else {
        return Ok(0);
    };
    let mut mates: Vec<(u32, Vec<f32>)> = Vec::new();
    for &c in &roles.others {
        if let Some(v) = centroid(turns, c, pcm, emb)? {
            mates.push((c, v));
        }
    }
    // Every scan window's level; only loud ones are embedded.
    let mut wins: Vec<(u64, u64, f32)> = Vec::new();
    for t in turns.iter().filter(|t| t.speaker.0 == teacher) {
        let len = t.end_ms.saturating_sub(t.start_ms);
        if len < 1_000 {
            continue;
        }
        if len < SCAN_WIN_MS {
            wins.push((t.start_ms, t.end_ms, level_db(pcm, t.start_ms, t.end_ms)));
            continue;
        }
        let mut s = t.start_ms;
        while s + SCAN_WIN_MS <= t.end_ms {
            wins.push((s, s + SCAN_WIN_MS, level_db(pcm, s, s + SCAN_WIN_MS)));
            s += SCAN_HOP_MS;
        }
        // The turn's last stretch, which the hop may have stepped past.
        if wins.last().is_some_and(|w| w.1 < t.end_ms) {
            let s = t.end_ms - SCAN_WIN_MS;
            wins.push((s, t.end_ms, level_db(pcm, s, t.end_ms)));
        }
    }
    if wins.is_empty() {
        return Ok(0);
    }
    let mut lv: Vec<f32> = wins.iter().map(|w| w.2).collect();
    lv.sort_by(f32::total_cmp);
    let median = lv[lv.len() / 2];
    let mut cands: Vec<Window> = Vec::new();
    for &(s, z, l) in &wins {
        if l - median < CAND_LOUDER_DB {
            continue;
        }
        let voice = unit(emb.embed(&pcm[(s * 16) as usize..((z * 16) as usize).min(pcm.len())])?);
        let to_teacher = cos_dist(&voice, &t_voice);
        let to_classmate = mates
            .iter()
            .map(|(_, m)| cos_dist(&voice, m))
            .fold(2.0f32, f32::min);
        if to_teacher >= CAND_DIST || to_classmate < to_teacher {
            cands.push(Window {
                start_ms: s,
                end_ms: z,
                louder_db: l - median,
                to_teacher,
                to_classmate,
                voice,
            });
        }
    }
    cands.sort_by_key(|w| w.start_ms);
    // Overlapping candidate windows form runs.
    let mut runs: Vec<Vec<Window>> = Vec::new();
    for w in cands {
        match runs.last_mut() {
            Some(r) if r.last().is_some_and(|l| w.start_ms <= l.end_ms) => r.push(w),
            _ => runs.push(vec![w]),
        }
    }
    let mut next_label = turns.iter().map(|t| t.speaker.0 + 1).max().unwrap_or(0);
    let mut new_mates: Vec<(u32, Vec<f32>)> = Vec::new();
    let mut found: Vec<SpeakerTurn> = Vec::new();
    for r in &runs {
        let n = r.len() as f32;
        let to_t = r.iter().map(|w| w.to_teacher).sum::<f32>() / n;
        let to_c = r.iter().map(|w| w.to_classmate).sum::<f32>() / n;
        let louder = r.iter().map(|w| w.louder_db).sum::<f32>() / n;
        if !((to_t >= RUN_DIST && louder >= RUN_LOUDER_DB) || to_c < to_t) {
            continue;
        }
        let mut sum = vec![0.0; t_voice.len()];
        for w in r {
            sum.iter_mut().zip(&w.voice).for_each(|(a, b)| *a += b);
        }
        let voice = unit(sum);
        let nearest = mates
            .iter()
            .chain(new_mates.iter())
            .map(|(l, m)| (*l, cos_dist(&voice, m)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let label = match nearest {
            Some((l, d)) if d <= SAME_CLASSMATE_DIST => l,
            _ => {
                let l = next_label;
                next_label += 1;
                new_mates.push((l, voice));
                roles.others.push(l);
                l
            }
        };
        let (s, z) = (
            r[0].start_ms,
            r.iter().map(|w| w.end_ms).max().unwrap_or(r[0].end_ms),
        );
        tracing::info!(
            start_ms = s,
            end_ms = z,
            label,
            to_teacher = to_t,
            louder_db = louder,
            "classmate inside a teacher turn"
        );
        found.push(SpeakerTurn {
            start_ms: s,
            end_ms: z,
            speaker: SpeakerId(label),
            confidence: 1.0,
        });
    }
    if found.is_empty() {
        return Ok(0);
    }
    // Cut the teacher's turns around each stretch.
    let mut out: Vec<SpeakerTurn> = Vec::with_capacity(turns.len() + 2 * found.len());
    for t in turns.iter() {
        if t.speaker.0 != teacher {
            out.push(*t);
            continue;
        }
        let mut pieces = vec![(t.start_ms, t.end_ms)];
        for f in &found {
            pieces = pieces
                .into_iter()
                .flat_map(|(a, b)| {
                    if f.end_ms <= a || f.start_ms >= b {
                        vec![(a, b)]
                    } else {
                        [(a, f.start_ms), (f.end_ms, b)]
                            .into_iter()
                            .filter(|(x, y)| y > x)
                            .collect()
                    }
                })
                .collect();
        }
        out.extend(pieces.into_iter().map(|(a, b)| SpeakerTurn {
            start_ms: a,
            end_ms: b,
            ..*t
        }));
    }
    let n = found.len();
    out.extend(found);
    out.sort_by_key(|t| t.start_ms);
    *turns = out;
    roles.others.sort_unstable();
    Ok(n)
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
        let (r, merge) = lecture_roles(&turns, &p, None)
            .ok()
            .flatten()
            .unwrap_or_default();
        assert_eq!(r.focus, Some(1));
        assert_eq!(r.others, vec![0, 2]);
        assert!(merge.is_empty());
    }

    #[test]
    fn a_split_teacher_is_merged_back() -> Result<()> {
        // Clusters 0 and 1 are one voice in long turns; 2 is a classmate.
        let turns = [
            turn(0, 20_000, 0),
            turn(20_000, 32_000, 1),
            turn(32_000, 50_000, 0),
            turn(51_000, 53_000, 2),
        ];
        let mut p = room();
        put(&mut p, 51_000, 53_000, 0.3, true);
        let (r, merge) = lecture_roles(&turns, &p, Some(&mut SignVoice))?.unwrap_or_default();
        assert_eq!(
            (r.focus, r.others.clone(), merge),
            (Some(0), vec![2], vec![1])
        );
        // Without a way to compare voices nothing is merged.
        let (r, merge) = lecture_roles(&turns, &p, None)?.unwrap_or_default();
        assert_eq!((r.others, merge), (vec![1, 2], vec![]));
        Ok(())
    }

    #[test]
    fn a_classmate_in_long_turns_at_the_teachers_level_is_not_merged() -> Result<()> {
        // The teacher walked over: as loud as the classmate, who talks in
        // long turns (a presentation). Different voices: no merge.
        let turns = [
            turn(0, 30_000, 0),
            turn(30_000, 45_000, 1),
            turn(46_000, 58_000, 0),
        ];
        let mut p = vec![0.3f32; 60 * 16_000];
        put(&mut p, 30_000, 45_000, 0.3, true);
        let (r, merge) = lecture_roles(&turns, &p, Some(&mut SignVoice))?.unwrap_or_default();
        assert_eq!((r.focus, r.others, merge), (Some(0), vec![1], vec![]));
        Ok(())
    }

    /// A voice is the share of sign changes between samples: the teacher's
    /// audio is a constant (no changes), a classmate's alternates sign.
    struct SignVoice;
    impl Embedder for SignVoice {
        fn dim(&self) -> usize {
            2
        }
        fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>> {
            let flips = pcm.windows(2).filter(|w| w[0] * w[1] < 0.0).count() as f32
                / pcm.len().max(2) as f32;
            Ok(vec![1.0 - flips, flips])
        }
    }

    /// 60 s of a quiet teacher (constant 0.05).
    fn room() -> Vec<f32> {
        vec![0.05f32; 60 * 16_000]
    }
    fn put(p: &mut [f32], a: u64, z: u64, amp: f32, classmate: bool) {
        for (i, x) in p[(a * 16) as usize..(z * 16) as usize]
            .iter_mut()
            .enumerate()
        {
            *x = if classmate && i % 2 == 1 { -amp } else { amp };
        }
    }

    #[test]
    fn a_classmate_inside_a_teacher_turn_is_found() -> Result<()> {
        let mut p = room();
        put(&mut p, 12_000, 15_000, 0.3, true); // remark inside the teacher's turn
        put(&mut p, 40_000, 43_000, 0.3, true); // the same classmate, own turn
        let mut turns = vec![
            turn(0, 30_000, 0),
            turn(40_000, 43_000, 1),
            turn(44_000, 58_000, 0),
        ];
        let mut roles = SpeakerRoles {
            focus: Some(0),
            others: vec![1],
            ..Default::default()
        };
        let n = find_classmates(&mut turns, &mut roles, &p, &mut SignVoice)?;
        assert_eq!(n, 1);
        assert_eq!(roles.others, vec![1]);
        let mate: Vec<_> = turns.iter().filter(|t| t.speaker.0 == 1).collect();
        assert_eq!(mate.len(), 2);
        assert!(
            mate[0].start_ms >= 11_000 && mate[0].end_ms <= 16_000,
            "{:?}",
            mate[0]
        );
        // The teacher keeps the rest of the turn, on both sides.
        assert!(turns
            .iter()
            .any(|t| t.speaker.0 == 0 && t.end_ms == mate[0].start_ms));
        assert!(turns
            .iter()
            .any(|t| t.speaker.0 == 0 && t.start_ms == mate[0].end_ms));
        Ok(())
    }

    #[test]
    fn a_remark_at_the_end_of_a_teacher_turn_is_found_to_its_end() -> Result<()> {
        let mut p = room();
        // The turn ends 1.2 s into a remark: off the hop grid.
        put(&mut p, 26_800, 29_300, 0.3, true);
        let mut turns = vec![turn(0, 29_300, 0), turn(31_000, 58_000, 0)];
        let mut roles = SpeakerRoles {
            focus: Some(0),
            ..Default::default()
        };
        assert_eq!(
            find_classmates(&mut turns, &mut roles, &p, &mut SignVoice)?,
            1
        );
        let m = turns
            .iter()
            .find(|t| t.speaker.0 != 0)
            .copied()
            .unwrap_or(turn(0, 0, 0));
        assert_eq!(m.end_ms, 29_300, "{m:?}");
        Ok(())
    }

    #[test]
    fn an_unseen_classmate_becomes_a_new_one() -> Result<()> {
        let mut p = room();
        put(&mut p, 12_000, 15_000, 0.3, true);
        put(&mut p, 32_000, 35_000, 0.3, true);
        let mut turns = vec![turn(0, 58_000, 0)];
        let mut roles = SpeakerRoles {
            focus: Some(0),
            others: vec![],
            ..Default::default()
        };
        assert_eq!(
            find_classmates(&mut turns, &mut roles, &p, &mut SignVoice)?,
            2
        );
        // Both remarks sound alike: one new classmate.
        assert_eq!(roles.others, vec![1]);
        assert_eq!(turns.iter().filter(|t| t.speaker.0 == 1).count(), 2);
        Ok(())
    }

    #[test]
    fn the_teacher_raising_their_voice_stays_the_teacher() -> Result<()> {
        let mut p = room();
        put(&mut p, 12_000, 18_000, 0.3, false); // louder, same voice
        let mut turns = vec![turn(0, 58_000, 0)];
        let mut roles = SpeakerRoles {
            focus: Some(0),
            ..Default::default()
        };
        assert_eq!(
            find_classmates(&mut turns, &mut roles, &p, &mut SignVoice)?,
            0
        );
        assert_eq!(turns.len(), 1);
        Ok(())
    }

    #[test]
    fn no_speech_no_roles() {
        assert!(matches!(lecture_roles(&[], &[], None), Ok(None)));
    }
}
