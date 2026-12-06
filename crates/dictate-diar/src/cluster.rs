//! Average-linkage agglomerative clustering on cosine distance. Used to
//! cluster embeddings, to re-assign segments after user corrections, and by
//! the online diarizer.

pub fn l2_normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

pub fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 1.0;
    }
    1.0 - dot / (na.sqrt() * nb.sqrt())
}

pub fn centroid(vs: &[&[f32]]) -> Vec<f32> {
    let dim = vs.first().map_or(0, |v| v.len());
    let mut c = vec![0.0; dim];
    for v in vs {
        for (ci, x) in c.iter_mut().zip(v.iter()) {
            *ci += x;
        }
    }
    l2_normalize(&mut c);
    c
}

/// Cluster `embeddings`. Stops at `k` clusters if given, else when the
/// closest pair is farther than `threshold`. Returns a label per input,
/// relabelled 0.. in order of first appearance.
pub fn agglomerative(embeddings: &[Vec<f32>], k: Option<usize>, threshold: f32) -> Vec<usize> {
    let n = embeddings.len();
    if n == 0 {
        return Vec::new();
    }
    let mut clusters: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    // Pairwise distances between original points.
    let mut d = vec![0.0f32; n * n];
    for i in 0..n {
        for j in (i + 1)..n {
            let x = cosine_distance(&embeddings[i], &embeddings[j]);
            d[i * n + j] = x;
            d[j * n + i] = x;
        }
    }
    let avg = |a: &[usize], b: &[usize]| {
        let mut s = 0.0;
        for &i in a {
            for &j in b {
                s += d[i * n + j];
            }
        }
        s / (a.len() * b.len()) as f32
    };
    let target = k.unwrap_or(1).max(1);
    while clusters.len() > target {
        let mut best = (f32::INFINITY, 0, 0);
        for a in 0..clusters.len() {
            for b in (a + 1)..clusters.len() {
                let x = avg(&clusters[a], &clusters[b]);
                if x < best.0 {
                    best = (x, a, b);
                }
            }
        }
        if k.is_none() && best.0 > threshold {
            break;
        }
        let merged = clusters.swap_remove(best.2);
        clusters[best.1].extend(merged);
    }
    let mut labels = vec![0usize; n];
    let mut order: Vec<(usize, usize)> = clusters
        .iter()
        .enumerate()
        .map(|(ci, c)| (c.iter().copied().min().unwrap_or(0), ci))
        .collect();
    order.sort();
    for (new_label, (_, ci)) in order.into_iter().enumerate() {
        for &i in &clusters[ci] {
            labels[i] = new_label;
        }
    }
    labels
}

/// After the user moves some segments to a speaker, re-assign *uncertain*
/// segments to the nearest corrected centroid (SPEC §5.5 corrections).
/// `fixed[i]` is the user-confirmed label; `current[i]` the diarizer label;
/// `confidence[i]` < `min_conf` marks a segment as uncertain.
pub fn propagate_corrections(
    embeddings: &[Vec<f32>],
    current: &[usize],
    fixed: &[Option<usize>],
    confidence: &[f32],
    min_conf: f32,
) -> Vec<usize> {
    let mut by_label: std::collections::BTreeMap<usize, Vec<&[f32]>> = Default::default();
    for (i, e) in embeddings.iter().enumerate() {
        let l = fixed[i].unwrap_or(current[i]);
        by_label.entry(l).or_default().push(e);
    }
    let cents: Vec<(usize, Vec<f32>)> = by_label.iter().map(|(l, v)| (*l, centroid(v))).collect();
    (0..embeddings.len())
        .map(|i| {
            if let Some(f) = fixed[i] {
                return f;
            }
            if confidence[i] >= min_conf {
                return current[i];
            }
            cents
                .iter()
                .map(|(l, c)| (cosine_distance(&embeddings[i], c), *l))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(current[i], |(_, l)| l)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pts() -> Vec<Vec<f32>> {
        vec![
            vec![1.0, 0.0, 0.05],
            vec![0.98, 0.05, 0.0],
            vec![0.0, 1.0, 0.0],
            vec![0.05, 0.97, 0.02],
            vec![0.0, 0.0, 1.0],
        ]
    }

    #[test]
    fn threshold_estimates_three_speakers() {
        assert_eq!(agglomerative(&pts(), None, 0.3), vec![0, 0, 1, 1, 2]);
    }

    #[test]
    fn fixed_k() {
        let l = agglomerative(&pts(), Some(2), 0.0);
        assert_eq!(l.iter().copied().max(), Some(1));
        assert_eq!(l[0], l[1]);
    }

    #[test]
    fn corrections_pull_uncertain_points() {
        let e = pts();
        let current = vec![0, 0, 1, 0, 2];
        let fixed = vec![None, None, Some(1), None, None];
        let conf = vec![0.9, 0.9, 0.9, 0.2, 0.9];
        assert_eq!(
            propagate_corrections(&e, &current, &fixed, &conf, 0.5),
            vec![0, 0, 1, 1, 2]
        );
    }
}
