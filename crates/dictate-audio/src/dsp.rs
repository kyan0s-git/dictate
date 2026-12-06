//! Always-on capture DSP (SPEC §5.3 rule 4): DC removal / high-pass at 80 Hz,
//! level metering and clipping detection.

/// Second-order Butterworth high-pass (biquad, direct form I).
#[derive(Debug, Clone)]
pub struct HighPass {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl HighPass {
    pub fn new(cutoff_hz: f32, sample_rate: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        for s in buf.iter_mut() {
            let x = *s;
            let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
                - self.a1 * self.y1
                - self.a2 * self.y2;
            self.x2 = self.x1;
            self.x1 = x;
            self.y2 = self.y1;
            self.y1 = y;
            *s = y;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Level {
    pub rms_dbfs: f32,
    pub peak: f32,
    pub clipped: bool,
}

pub fn level(buf: &[f32]) -> Level {
    if buf.is_empty() {
        return Level {
            rms_dbfs: -120.0,
            peak: 0.0,
            clipped: false,
        };
    }
    let mut sum = 0.0f64;
    let mut peak = 0.0f32;
    for &s in buf {
        sum += f64::from(s) * f64::from(s);
        peak = peak.max(s.abs());
    }
    let rms = (sum / buf.len() as f64).sqrt() as f32;
    Level {
        rms_dbfs: 20.0 * rms.max(1e-6).log10(),
        peak,
        clipped: peak >= 0.999,
    }
}

pub fn f32_to_i16(buf: &[f32]) -> Vec<i16> {
    buf.iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect()
}

pub fn i16_to_f32(buf: &[i16]) -> Vec<f32> {
    buf.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

/// Average interleaved channels down to mono.
pub fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks_exact(channels)
        .map(|f| f.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Split interleaved samples into per-channel buffers.
pub fn deinterleave<T: Copy>(interleaved: &[T], channels: usize) -> Vec<Vec<T>> {
    let channels = channels.max(1);
    let mut out = vec![Vec::with_capacity(interleaved.len() / channels); channels];
    for frame in interleaved.chunks_exact(channels) {
        for (c, &s) in frame.iter().enumerate() {
            out[c].push(s);
        }
    }
    out
}

pub fn interleave<T: Copy + Default>(channels: &[Vec<T>]) -> Vec<T> {
    let n = channels.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = Vec::with_capacity(n * channels.len());
    for i in 0..n {
        for ch in channels {
            out.push(ch.get(i).copied().unwrap_or_default());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highpass_removes_dc() {
        let mut hp = HighPass::new(80.0, 16_000.0);
        let mut buf = vec![0.5f32; 16_000];
        hp.process(&mut buf);
        assert!(buf[15_999].abs() < 1e-3);
    }

    #[test]
    fn level_and_clip() {
        let l = level(&[1.0, -1.0]);
        assert!(l.clipped && l.rms_dbfs.abs() < 0.01);
        assert!(level(&[]).rms_dbfs < -100.0);
    }

    #[test]
    fn interleave_roundtrip() {
        let x = vec![1i16, 2, 3, 4, 5, 6];
        assert_eq!(interleave(&deinterleave(&x, 2)), x);
    }
}
