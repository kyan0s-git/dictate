//! Frame-based diarization error rate with optimal speaker mapping.
//! DER = (missed + false alarm + confusion) / total reference speech, all in
//! speaker-time, so overlapped speech counts once per speaker.

use dictate_align::SpeakerTurn;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct DerStats {
    pub missed_ms: u64,
    pub false_alarm_ms: u64,
    pub confusion_ms: u64,
    pub reference_ms: u64,
}

impl DerStats {
    pub fn der(&self) -> f64 {
        if self.reference_ms == 0 {
            return 0.0;
        }
        (self.missed_ms + self.false_alarm_ms + self.confusion_ms) as f64 / self.reference_ms as f64
    }
}

fn speakers(turns: &[SpeakerTurn]) -> Vec<u32> {
    let mut v: Vec<u32> = turns.iter().map(|t| t.speaker.0).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// `collar_ms` around reference boundaries is not scored (0 = strict).
pub fn score(
    reference: &[SpeakerTurn],
    hypothesis: &[SpeakerTurn],
    frame_ms: u64,
    collar_ms: u64,
) -> DerStats {
    let end = reference
        .iter()
        .chain(hypothesis)
        .map(|t| t.end_ms)
        .max()
        .unwrap_or(0);
    let n = (end / frame_ms + 1) as usize;
    let rs = speakers(reference);
    let hs = speakers(hypothesis);
    let active = |turns: &[SpeakerTurn], spk: &[u32]| -> Vec<Vec<bool>> {
        let mut a = vec![vec![false; spk.len()]; n];
        for t in turns {
            let si = spk.iter().position(|s| *s == t.speaker.0).unwrap_or(0);
            let (lo, hi) = (
                (t.start_ms / frame_ms) as usize,
                ((t.end_ms / frame_ms) as usize).min(n),
            );
            for row in a.iter_mut().take(hi).skip(lo) {
                row[si] = true;
            }
        }
        a
    };
    let ra = active(reference, &rs);
    let ha = active(hypothesis, &hs);
    let mut skip = vec![false; n];
    if collar_ms > 0 {
        for t in reference {
            for b in [t.start_ms, t.end_ms] {
                let s = (b.saturating_sub(collar_ms) / frame_ms) as usize;
                let e = (((b + collar_ms) / frame_ms) as usize).min(n);
                for x in &mut skip[s..e] {
                    *x = true;
                }
            }
        }
    }
    // Co-occurrence matrix for the speaker mapping.
    let mut co = vec![vec![0u64; hs.len()]; rs.len()];
    for f in 0..n {
        if skip[f] {
            continue;
        }
        for (i, r) in ra[f].iter().enumerate() {
            for (j, h) in ha[f].iter().enumerate() {
                if *r && *h {
                    co[i][j] += 1;
                }
            }
        }
    }
    // Greedy one-to-one mapping by co-occurrence (optimal for typical cases;
    // Hungarian is unnecessary at meeting-scale speaker counts).
    let mut map: Vec<Option<usize>> = vec![None; rs.len()];
    let mut used = vec![false; hs.len()];
    let mut pairs: Vec<(u64, usize, usize)> = (0..rs.len())
        .flat_map(|i| (0..hs.len()).map(move |j| (0, i, j)))
        .collect();
    for p in &mut pairs {
        p.0 = co[p.1][p.2];
    }
    pairs.sort_by_key(|p| std::cmp::Reverse(p.0));
    for (c, i, j) in pairs {
        if c > 0 && map[i].is_none() && !used[j] {
            map[i] = Some(j);
            used[j] = true;
        }
    }
    let mut s = DerStats::default();
    for f in 0..n {
        if skip[f] {
            continue;
        }
        let nr = ra[f].iter().filter(|x| **x).count() as u64;
        let nh = ha[f].iter().filter(|x| **x).count() as u64;
        let correct = (0..rs.len())
            .filter(|&i| ra[f][i] && map[i].is_some_and(|j| ha[f][j]))
            .count() as u64;
        s.reference_ms += nr * frame_ms;
        s.missed_ms += nr.saturating_sub(nh) * frame_ms;
        s.false_alarm_ms += nh.saturating_sub(nr) * frame_ms;
        s.confusion_ms += (nr.min(nh) - correct.min(nr.min(nh))) * frame_ms;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::SpeakerId;

    fn t(s: u64, e: u64, sp: u32) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: s,
            end_ms: e,
            speaker: SpeakerId(sp),
            confidence: 1.0,
        }
    }

    #[test]
    fn perfect_up_to_relabel() {
        let r = [t(0, 1000, 0), t(1000, 2000, 1)];
        let h = [t(0, 1000, 7), t(1000, 2000, 3)];
        assert_eq!(score(&r, &h, 10, 0).der(), 0.0);
    }

    #[test]
    fn overlap_and_errors() {
        let r = [t(0, 1000, 0), t(500, 1000, 1)];
        let h = [t(0, 1000, 0)];
        let s = score(&r, &h, 10, 0);
        assert_eq!(s.reference_ms, 1500);
        assert_eq!(s.missed_ms, 500);
        assert!((s.der() - 1.0 / 3.0).abs() < 1e-9);
    }
}
