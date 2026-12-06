//! Levenshtein word alignment, shared by WER scoring, ROVER merging and
//! live/final agreement confidence.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignOp {
    /// Same word at (ref index, hyp index).
    Match(usize, usize),
    Substitute(usize, usize),
    /// Word only in the reference.
    Delete(usize),
    /// Word only in the hypothesis.
    Insert(usize),
}

/// Minimal-edit alignment of two token sequences under `eq`.
/// O(n·m) time and memory; callers chunk very long inputs.
pub fn align_words<T, F: Fn(&T, &T) -> bool>(
    reference: &[T],
    hypothesis: &[T],
    eq: F,
) -> Vec<AlignOp> {
    let (n, m) = (reference.len(), hypothesis.len());
    let w = m + 1;
    let mut d = vec![0u32; (n + 1) * w];
    for i in 0..=n {
        d[i * w] = i as u32;
    }
    for (j, cell) in d.iter_mut().take(w).enumerate() {
        *cell = j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub =
                d[(i - 1) * w + j - 1] + u32::from(!eq(&reference[i - 1], &hypothesis[j - 1]));
            let del = d[(i - 1) * w + j] + 1;
            let ins = d[i * w + j - 1] + 1;
            d[i * w + j] = sub.min(del).min(ins);
        }
    }
    let mut ops = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        if i > 0 && j > 0 {
            let same = eq(&reference[i - 1], &hypothesis[j - 1]);
            if d[i * w + j] == d[(i - 1) * w + j - 1] + u32::from(!same) {
                ops.push(if same {
                    AlignOp::Match(i - 1, j - 1)
                } else {
                    AlignOp::Substitute(i - 1, j - 1)
                });
                i -= 1;
                j -= 1;
                continue;
            }
        }
        if i > 0 && d[i * w + j] == d[(i - 1) * w + j] + 1 {
            ops.push(AlignOp::Delete(i - 1));
            i -= 1;
        } else {
            ops.push(AlignOp::Insert(j - 1));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

/// Character-level edit distance (for fuzzy vocabulary matching).
pub fn char_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            cur[j] = (prev[j - 1] + usize::from(a[i - 1] != b[j - 1]))
                .min(prev[j] + 1)
                .min(cur[j - 1] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_alignment() {
        let r = ["the", "cat", "sat"];
        let h = ["the", "bat", "sat", "down"];
        let ops = align_words(&r, &h, |a, b| a == b);
        assert_eq!(
            ops,
            vec![
                AlignOp::Match(0, 0),
                AlignOp::Substitute(1, 1),
                AlignOp::Match(2, 2),
                AlignOp::Insert(3)
            ]
        );
    }

    #[test]
    fn char_dist() {
        assert_eq!(char_distance("kitten", "sitting"), 3);
        assert_eq!(char_distance("", "ab"), 2);
    }

    proptest::proptest! {
        #[test]
        fn ops_cover_both_sequences(r in proptest::collection::vec(0u8..4, 0..20), h in proptest::collection::vec(0u8..4, 0..20)) {
            let ops = align_words(&r, &h, |a, b| a == b);
            let refs = ops.iter().filter(|o| !matches!(o, AlignOp::Insert(_))).count();
            let hyps = ops.iter().filter(|o| !matches!(o, AlignOp::Delete(_))).count();
            proptest::prop_assert_eq!(refs, r.len());
            proptest::prop_assert_eq!(hyps, h.len());
        }
    }
}
