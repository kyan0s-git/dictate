//! Online (live, provisional) diarization by incremental centroid matching
//! (SPEC §5.5 "Live"). Labels may change in the final pass.

use crate::cluster::{cosine_distance, l2_normalize};
use dictate_core::SpeakerId;

pub struct OnlineDiarizer {
    centroids: Vec<(Vec<f32>, usize)>,
    pub threshold: f32,
    pub max_speakers: usize,
    /// Label offset (1 in channel-aware mode where 0 is "You").
    pub first_label: u32,
}

impl OnlineDiarizer {
    pub fn new(threshold: f32, max_speakers: usize, first_label: u32) -> Self {
        Self {
            centroids: Vec::new(),
            threshold,
            max_speakers,
            first_label,
        }
    }

    /// Assign a provisional speaker to one utterance embedding.
    pub fn assign(&mut self, embedding: &[f32]) -> SpeakerId {
        let mut e = embedding.to_vec();
        l2_normalize(&mut e);
        let best = self
            .centroids
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (cosine_distance(&e, c), i))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let idx = match best {
            Some((d, i)) if d <= self.threshold || self.centroids.len() >= self.max_speakers => i,
            _ => {
                self.centroids.push((e.clone(), 0));
                self.centroids.len() - 1
            }
        };
        let (c, n) = &mut self.centroids[idx];
        // Running mean on the unit sphere.
        let w = *n as f32;
        for (ci, x) in c.iter_mut().zip(&e) {
            *ci = (*ci * w + x) / (w + 1.0);
        }
        l2_normalize(c);
        *n += 1;
        SpeakerId(self.first_label + idx as u32)
    }

    pub fn num_speakers(&self) -> usize {
        self.centroids.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_similar_utterances() {
        let mut d = OnlineDiarizer::new(0.3, 4, 1);
        assert_eq!(d.assign(&[1.0, 0.0]), SpeakerId(1));
        assert_eq!(d.assign(&[0.0, 1.0]), SpeakerId(2));
        assert_eq!(d.assign(&[0.95, 0.1]), SpeakerId(1));
        assert_eq!(d.num_speakers(), 2);
    }
}
