//! Resampling device audio to the 16 kHz pipeline rate (SPEC §4.1).

use dictate_core::{DictateError, Result};
use rubato::{FftFixedIn, Resampler};

/// Streaming mono resampler with an internal input buffer so callers can push
/// arbitrary block sizes from the audio callback.
pub struct StreamResampler {
    inner: Option<FftFixedIn<f32>>,
    pending: Vec<f32>,
    chunk: usize,
}

impl StreamResampler {
    pub fn new(from_rate: u32, to_rate: u32) -> Result<Self> {
        if from_rate == to_rate {
            return Ok(Self {
                inner: None,
                pending: Vec::new(),
                chunk: 0,
            });
        }
        let chunk = 1024;
        let r = FftFixedIn::<f32>::new(from_rate as usize, to_rate as usize, chunk, 2, 1)
            .map_err(|e| DictateError::Internal(format!("resampler: {e}")))?;
        Ok(Self {
            inner: Some(r),
            pending: Vec::new(),
            chunk,
        })
    }

    pub fn push(&mut self, input: &[f32]) -> Result<Vec<f32>> {
        let Some(r) = self.inner.as_mut() else {
            return Ok(input.to_vec());
        };
        self.pending.extend_from_slice(input);
        let mut out = Vec::new();
        while self.pending.len() >= self.chunk {
            let block: Vec<f32> = self.pending.drain(..self.chunk).collect();
            let res = r
                .process(&[block], None)
                .map_err(|e| DictateError::Internal(format!("resample: {e}")))?;
            if let Some(ch) = res.into_iter().next() {
                out.extend(ch);
            }
        }
        Ok(out)
    }

    /// Flush the tail, zero-padding the final block.
    pub fn finish(&mut self) -> Result<Vec<f32>> {
        if self.inner.is_none() || self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let real = self.pending.len();
        let pad = self.chunk - real;
        self.pending.extend(std::iter::repeat(0.0).take(pad));
        let out = self.push(&[])?;
        // Trim output proportional to padding.
        let keep = (out.len() * real) / self.chunk;
        Ok(out.into_iter().take(keep).collect())
    }
}

/// One-shot helper for file import.
pub fn resample_all(input: &[f32], from_rate: u32, to_rate: u32) -> Result<Vec<f32>> {
    let mut r = StreamResampler::new(from_rate, to_rate)?;
    let mut out = r.push(input)?;
    out.extend(r.finish()?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_scales_with_ratio() -> Result<()> {
        let x = vec![0.0f32; 48_000];
        let y = resample_all(&x, 48_000, 16_000)?;
        let expected = 16_000i64;
        assert!((y.len() as i64 - expected).abs() < 1_200, "got {}", y.len());
        Ok(())
    }

    #[test]
    fn passthrough_same_rate() -> Result<()> {
        assert_eq!(resample_all(&[0.1, 0.2], 16_000, 16_000)?, vec![0.1, 0.2]);
        Ok(())
    }
}
