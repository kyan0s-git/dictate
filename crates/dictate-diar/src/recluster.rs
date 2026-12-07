//! Second-stage speaker clustering (SPEC §5.5). The first pass (pyannote
//! segmentation + clustering in sherpa-onnx) finds where speech and speaker
//! changes are; its global clustering is unstable around the threshold (one
//! step either way splits a speaker or merges two). This stage keeps the
//! first pass's turn boundaries, embeds every turn in windows of about
//! [`WINDOW_MS`], and clusters the windows with average linkage.
//!
//! Measured on the eval sets (docs/BENCHMARKS.md): with 3D-Speaker CAM++
//! embeddings at a 0.7 cosine-distance threshold, DER fell on every
//! synthetic dev meeting and the 4-speaker case found 4 speakers; small
//! clusters are then folded into their nearest neighbour unless they own
//! a whole turn ([`absorb_small`]).

use crate::cluster::{agglomerative, l2_normalize};
use crate::{Embedder, SpeakerTurn};
use dictate_core::{Result, SpeakerId};

/// Target window length: long enough for a stable embedding, short enough
/// that a turn the first pass merged across a speaker change is split.
pub const WINDOW_MS: u64 = 3_000;
/// Windows shorter than this are not embedded (too little speech).
pub const MIN_WINDOW_MS: u64 = 800;
/// A cluster with less speech than this many ms, and less than
/// [`MIN_CLUSTER_FRAC`] of all speech, is not reported as its own speaker:
/// its windows join the nearest larger cluster. On real meetings (AMI)
/// average linkage leaves stray one-window clusters for coughs, laughs
/// and crosstalk; this rule removed them without merging any real speaker
/// on the eval sets.
pub const MIN_CLUSTER_MS: u64 = 10_000;
pub const MIN_CLUSTER_FRAC: f64 = 0.03;
/// ...unless the cluster holds a whole first-pass turn at least this long:
/// a participant who says one or two sentences in a meeting is a speaker,
/// not a stray. (Strays are fragments of other people's turns.)
pub const KEEP_TURN_MS: u64 = 5_000;

/// Move windows of clusters smaller than `max(min_ms, frac * total)` to
/// the large cluster whose mean embedding is most similar, except a
/// cluster that has every window of some turn at least `keep_turn_ms`
/// long. Embeddings must be L2-normalised; `wins` are the windows the
/// embeddings came from, over `turns`. When no cluster is kept, the
/// largest stays.
pub fn absorb_small(
    embs: &[Vec<f32>],
    wins: &[(u64, u64, usize)],
    turns: &[SpeakerTurn],
    labels: &[usize],
    min_ms: u64,
    frac: f64,
    keep_turn_ms: u64,
) -> Vec<usize> {
    let durs_ms: Vec<u64> = wins.iter().map(|(a, z, _)| z - a).collect();
    let owns_a_turn = |l: usize| {
        turns.iter().enumerate().any(|(ti, t)| {
            let mut mine = wins.iter().zip(labels).filter(|((_, _, w), _)| *w == ti);
            t.end_ms.saturating_sub(t.start_ms) >= keep_turn_ms
                && mine.clone().next().is_some()
                && mine.all(|(_, &x)| x == l)
        })
    };
    let total: u64 = durs_ms.iter().sum();
    let floor = (min_ms as f64).max(frac * total as f64);
    let mut size: std::collections::BTreeMap<usize, u64> = Default::default();
    for (&l, &d) in labels.iter().zip(&durs_ms) {
        *size.entry(l).or_default() += d;
    }
    let mut big: Vec<usize> = size
        .iter()
        .filter(|(&l, &d)| d as f64 >= floor || owns_a_turn(l))
        .map(|(&l, _)| l)
        .collect();
    if big.is_empty() {
        big.extend(size.iter().max_by_key(|(_, &d)| d).map(|(&l, _)| l));
    }
    let dim = embs.first().map_or(0, Vec::len);
    let centroids: Vec<(usize, Vec<f32>)> = big
        .iter()
        .map(|&l| {
            let mut c = vec![0.0f32; dim];
            for (e, _) in embs.iter().zip(labels).filter(|(_, &x)| x == l) {
                c.iter_mut().zip(e).for_each(|(a, b)| *a += b);
            }
            l2_normalize(&mut c);
            (l, c)
        })
        .collect();
    labels
        .iter()
        .zip(embs)
        .map(|(&l, e)| {
            if big.contains(&l) {
                return l;
            }
            let dot = |c: &[f32]| c.iter().zip(e).map(|(a, b)| a * b).sum::<f32>();
            centroids
                .iter()
                .max_by(|a, b| dot(&a.1).total_cmp(&dot(&b.1)))
                .map_or(l, |(cl, _)| *cl)
        })
        .collect()
}

/// Split each turn into roughly equal windows of about `win_ms`.
/// Returns (start_ms, end_ms, turn index); windows shorter than `min_ms`
/// are left out.
pub fn windows(turns: &[SpeakerTurn], win_ms: u64, min_ms: u64) -> Vec<(u64, u64, usize)> {
    let mut out = Vec::new();
    for (ti, t) in turns.iter().enumerate() {
        let len = t.end_ms.saturating_sub(t.start_ms);
        let n = ((len as f64 / win_ms.max(1) as f64).round() as u64).max(1);
        let step = len / n;
        for i in 0..n {
            let a = t.start_ms + i * step;
            let z = if i + 1 == n { t.end_ms } else { a + step };
            if z - a >= min_ms {
                out.push((a, z, ti));
            }
        }
    }
    out
}

/// Relabel `turns` from window `labels`: each window becomes a turn with
/// its cluster's speaker, and adjacent windows of one turn with the same
/// label merge back. A turn with no window (too short) takes the label of
/// the window nearest in time. Speakers are numbered by first appearance.
pub fn relabel(
    turns: &[SpeakerTurn],
    wins: &[(u64, u64, usize)],
    labels: &[usize],
) -> Vec<SpeakerTurn> {
    let mut out = relabel_from(turns, wins, labels).0;
    renumber(&mut out);
    out
}

/// [`relabel`] without renumbering, also returning the index of the
/// first-pass turn each output turn came from.
fn relabel_from(
    turns: &[SpeakerTurn],
    wins: &[(u64, u64, usize)],
    labels: &[usize],
) -> (Vec<SpeakerTurn>, Vec<usize>) {
    let mut out: Vec<SpeakerTurn> = Vec::new();
    let mut from: Vec<usize> = Vec::new();
    let nearest = |t: &SpeakerTurn| {
        let mid = (t.start_ms + t.end_ms) / 2;
        wins.iter()
            .zip(labels)
            .min_by_key(|((a, z, _), _)| {
                if mid < *a {
                    a - mid
                } else {
                    mid.saturating_sub(*z)
                }
            })
            .map(|(_, l)| *l)
    };
    for (ti, t) in turns.iter().enumerate() {
        let mine: Vec<(u64, u64, usize)> = wins
            .iter()
            .zip(labels)
            .filter(|((_, _, w), _)| *w == ti)
            .map(|((a, z, _), l)| (*a, *z, *l))
            .collect();
        if mine.is_empty() {
            if let Some(l) = nearest(t) {
                out.push(SpeakerTurn {
                    speaker: SpeakerId(l as u32),
                    ..*t
                });
                from.push(ti);
            }
            continue;
        }
        let n = mine.len();
        for (i, (a, z, l)) in mine.into_iter().enumerate() {
            // Windows tile the turn; stretch the ends over the parts that
            // were too short to embed.
            let start = if i == 0 { t.start_ms } else { a };
            let end = if i + 1 == n { t.end_ms } else { z };
            match out.last_mut() {
                Some(prev) if prev.speaker.0 as usize == l && prev.end_ms >= start && i > 0 => {
                    prev.end_ms = end;
                }
                _ => {
                    out.push(SpeakerTurn {
                        start_ms: start,
                        end_ms: end,
                        speaker: SpeakerId(l as u32),
                        confidence: t.confidence,
                    });
                    from.push(ti);
                }
            }
        }
    }
    (out, from)
}

/// Number speakers by first appearance.
fn renumber(out: &mut [SpeakerTurn]) {
    let mut order: Vec<u32> = Vec::new();
    for t in out.iter() {
        if !order.contains(&t.speaker.0) {
            order.push(t.speaker.0);
        }
    }
    for t in out.iter_mut() {
        t.speaker = SpeakerId(order.iter().position(|&s| s == t.speaker.0).unwrap_or(0) as u32);
    }
}

/// First-pass turns of different speakers that overlap by at least this
/// much keep different speakers after re-clustering (see [`keep_overlaps`]).
pub const KEEP_OVERLAP_MS: u64 = 200;

fn overlap_ms(a: &SpeakerTurn, b: &SpeakerTurn) -> u64 {
    a.end_ms
        .min(b.end_ms)
        .saturating_sub(a.start_ms.max(b.start_ms))
}

/// Re-clustering embeds windows; a window over two voices gets a mixed
/// embedding, and the shorter of two overlapping turns (often a short
/// interjection) then takes the other speaker's label, erasing the
/// overlap. On AMI this cut the overlap the first pass found from 53-61 %
/// of the reference's to 11-13 %. Where the first pass gave two
/// overlapping turns different speakers but `out` gives them one label,
/// the shorter turn's parts with that label move to the label its
/// first-pass speaker mostly got elsewhere, when that label differs.
fn keep_overlaps(
    turns: &[SpeakerTurn],
    wins: &[(u64, u64, usize)],
    labels: &[usize],
    out: &mut [SpeakerTurn],
    from: &[usize],
) {
    // Where each first-pass speaker's windows away from overlap went.
    let mut votes: std::collections::BTreeMap<(u32, usize), u64> = Default::default();
    for (&(a, z, ti), &l) in wins.iter().zip(labels) {
        let t = &turns[ti];
        let w = SpeakerTurn {
            start_ms: a,
            end_ms: z,
            ..*t
        };
        let clean = turns
            .iter()
            .all(|o| o.speaker == t.speaker || overlap_ms(o, &w) == 0);
        if clean {
            *votes.entry((t.speaker.0, l)).or_default() += z - a;
        }
    }
    let home = |spk: u32| {
        votes
            .iter()
            .filter(|((s, _), _)| *s == spk)
            .max_by_key(|(_, &d)| d)
            .map(|((_, l), _)| *l as u32)
    };
    for i in 0..turns.len() {
        for j in i + 1..turns.len() {
            let (ti, tj) = (&turns[i], &turns[j]);
            if ti.speaker == tj.speaker || overlap_ms(ti, tj) < KEEP_OVERLAP_MS {
                continue;
            }
            let (short, long) = if ti.end_ms - ti.start_ms <= tj.end_ms - tj.start_ms {
                (i, j)
            } else {
                (j, i)
            };
            let span = SpeakerTurn {
                start_ms: turns[i].start_ms.max(turns[j].start_ms),
                end_ms: turns[i].end_ms.min(turns[j].end_ms),
                ..turns[short]
            };
            // Labels the longer turn has inside the overlap.
            let long_labels: Vec<u32> = out
                .iter()
                .zip(from)
                .filter(|(o, &f)| f == long && overlap_ms(o, &span) > 0)
                .map(|(o, _)| o.speaker.0)
                .collect();
            let Some(to) = home(turns[short].speaker.0) else {
                continue;
            };
            if long_labels.contains(&to) {
                continue;
            }
            for (o, &f) in out.iter_mut().zip(from) {
                if f == short && long_labels.contains(&o.speaker.0) {
                    o.speaker = SpeakerId(to);
                }
            }
        }
    }
}

/// Re-cluster `turns` over `pcm` (16 kHz mono). `num_speakers` forces the
/// count; otherwise clusters merge while closer than `threshold`. Returns
/// the first pass unchanged when there is nothing to embed.
pub fn recluster(
    turns: &[SpeakerTurn],
    pcm: &[f32],
    embedder: &mut dyn Embedder,
    threshold: f32,
    num_speakers: Option<usize>,
    keep_overlapping: bool,
) -> Result<Vec<SpeakerTurn>> {
    let wins = windows(turns, WINDOW_MS, MIN_WINDOW_MS);
    if wins.is_empty() {
        return Ok(turns.to_vec());
    }
    let mut embs = Vec::with_capacity(wins.len());
    for &(a, z, _) in &wins {
        let (s, e) = ((a * 16) as usize, ((z * 16) as usize).min(pcm.len()));
        let mut v = embedder.embed(&pcm[s.min(e)..e])?;
        l2_normalize(&mut v);
        embs.push(v);
    }
    let mut labels = agglomerative(&embs, num_speakers, threshold);
    if num_speakers.is_none() {
        labels = absorb_small(
            &embs,
            &wins,
            turns,
            &labels,
            MIN_CLUSTER_MS,
            MIN_CLUSTER_FRAC,
            KEEP_TURN_MS,
        );
    }
    let (mut out, from) = relabel_from(turns, &wins, &labels);
    if keep_overlapping {
        keep_overlaps(turns, &wins, &labels, &mut out, &from);
    }
    renumber(&mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(a: u64, z: u64, s: u32) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: a,
            end_ms: z,
            speaker: SpeakerId(s),
            confidence: 1.0,
        }
    }

    #[test]
    fn windows_tile_turns() {
        let w = windows(&[turn(0, 7_000, 0), turn(8_000, 8_500, 1)], 3_000, 800);
        // 7 s -> two 3.5 s windows; the 0.5 s turn is too short.
        assert_eq!(w, vec![(0, 3_500, 0), (3_500, 7_000, 0)]);
    }

    #[test]
    fn overlapping_interjection_keeps_its_speaker() {
        // Speaker 1 interjects inside speaker 0's turn and later speaks
        // alone. Re-clustering labelled the interjection's mixed window
        // like speaker 0; it moves back to the label speaker 1 got alone.
        let turns = [
            turn(0, 9_000, 0),
            turn(3_000, 4_500, 1),
            turn(10_000, 16_000, 1),
        ];
        let wins = windows(&turns, 3_000, 800);
        assert_eq!(wins.len(), 6);
        let labels = [7, 7, 7, 7, 3, 3];
        let (mut out, from) = relabel_from(&turns, &wins, &labels);
        keep_overlaps(&turns, &wins, &labels, &mut out, &from);
        renumber(&mut out);
        let got: Vec<(u64, u32)> = out.iter().map(|t| (t.start_ms, t.speaker.0)).collect();
        assert_eq!(got, vec![(0, 0), (3_000, 1), (10_000, 1)]);
        // Without overlap nothing moves: two turns of one speaker stay merged.
        let plain = relabel(&turns[..1], &wins[..3], &[7, 7, 7]);
        assert_eq!(plain.len(), 1);
    }

    #[test]
    fn relabel_splits_merges_and_fills() {
        let turns = [
            turn(0, 6_000, 0),
            turn(6_200, 6_600, 0),
            turn(7_000, 10_000, 1),
        ];
        let wins = windows(&turns, 3_000, 800);
        assert_eq!(wins.len(), 3);
        // The first turn holds two speakers (labels 5 then 2); the short
        // turn joins its nearest window (label 2, 0.4 s away); the last
        // turn is label 5 again.
        let out = relabel(&turns, &wins, &[5, 2, 5]);
        let got: Vec<(u64, u64, u32)> = out
            .iter()
            .map(|t| (t.start_ms, t.end_ms, t.speaker.0))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, 3_000, 0),
                (3_000, 6_000, 1),
                (6_200, 6_600, 1),
                (7_000, 10_000, 0)
            ]
        );
        // Same label twice in a turn merges.
        let out = relabel(&turns, &wins, &[4, 4, 4]);
        assert_eq!((out[0].start_ms, out[0].end_ms), (0, 6_000));
        assert!(out.iter().all(|t| t.speaker.0 == 0));
    }

    #[test]
    fn small_clusters_join_the_nearest_large_one() {
        let e = |x: f32, y: f32| {
            let mut v = vec![x, y];
            l2_normalize(&mut v);
            v
        };
        let embs = vec![e(1.0, 0.0), e(0.0, 1.0), e(0.9, 0.2), e(0.1, 1.0)];
        // Turns 0 and 1 hold 60 s each; labels 7 (turn 2, 2 s) and 9
        // (turn 3, 1 s) own no turn of 5 s or more.
        let mut turns = [
            turn(0, 60_000, 0),
            turn(60_000, 120_000, 1),
            turn(120_000, 122_000, 2),
            turn(126_000, 127_000, 3),
        ];
        let wins = [
            (0, 60_000, 0),
            (60_000, 120_000, 1),
            (120_000, 122_000, 2),
            (126_000, 127_000, 3),
        ];
        let out = absorb_small(&embs, &wins, &turns, &[0, 1, 7, 9], 10_000, 0.03, 5_000);
        assert_eq!(out, vec![0, 1, 0, 1]);
        // A short speaker who owns a whole 6 s turn is kept.
        turns[2].end_ms = 126_000;
        let wins6 = [
            (0, 60_000, 0),
            (60_000, 120_000, 1),
            (120_000, 126_000, 2),
            (126_000, 127_000, 3),
        ];
        let out = absorb_small(&embs, &wins6, &turns, &[0, 1, 7, 9], 10_000, 0.03, 5_000);
        assert_eq!(out, vec![0, 1, 7, 1]);
        // Nothing kept: everything joins the largest cluster (4, 60 s).
        let wins2 = [(0, 60_000, 0), (60_000, 90_000, 1)];
        let out = absorb_small(
            &embs[..2],
            &wins2,
            &turns[..2],
            &[4, 5],
            200_000,
            0.0,
            200_000,
        );
        assert_eq!(out, vec![4, 4]);
    }

    struct ByPitch;
    impl Embedder for ByPitch {
        fn dim(&self) -> usize {
            2
        }
        // "Speaker" = sign of the mean sample: a stand-in embedding.
        fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>> {
            let m: f32 = pcm.iter().sum::<f32>() / pcm.len().max(1) as f32;
            Ok(if m > 0.0 {
                vec![1.0, 0.1]
            } else {
                vec![0.1, 1.0]
            })
        }
    }

    #[test]
    fn recluster_fixes_a_split_speaker() -> Result<()> {
        // 0-12 s speaker A, 12-24 s B, 24-36 s A, but the first pass called the
        // third turn a new speaker 2.
        let mut pcm = vec![0.5f32; 36 * 16_000];
        pcm[12 * 16_000..24 * 16_000]
            .iter_mut()
            .for_each(|x| *x = -0.5);
        let first = [
            turn(0, 12_000, 0),
            turn(12_000, 24_000, 1),
            turn(24_000, 36_000, 2),
        ];
        let out = recluster(&first, &pcm, &mut ByPitch, 0.5, None, false)?;
        let spk: Vec<u32> = out.iter().map(|t| t.speaker.0).collect();
        assert_eq!(spk, vec![0, 1, 0]);
        Ok(())
    }
}
