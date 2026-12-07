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

/// Level the loud parts of a recording are brought to by [`speech_gain`].
pub const SPEECH_TARGET_DBFS: f32 = -20.0;
/// Most a quiet recording is boosted by [`speech_gain`].
pub const MAX_SPEECH_GAIN_DB: f32 = 30.0;
/// A recording this close to the target is left alone: the models do not
/// need it, and a small nudge only perturbs borderline decisions (babble
/// WER moved from 10.0 to 16.4 % on a 2 dB change).
pub const MIN_SPEECH_GAIN_DB: f32 = 3.0;

/// Gain (linear) that brings a quiet recording's speech up to
/// [`SPEECH_TARGET_DBFS`], or 1.0 when it is loud enough already.
///
/// The speech level is estimated as the 90th percentile of 30 ms frame
/// levels across all `channels` (one gain for all of them, so their
/// relative levels, which the bleed check and the teacher/classmate
/// heuristics use, are kept). The gain is never below 1 and at most
/// [`MAX_SPEECH_GAIN_DB`]; a recording less than [`MIN_SPEECH_GAIN_DB`]
/// below the target, or digitally silent, is left alone.
pub fn speech_gain(channels: &[&[f32]]) -> f32 {
    const FRAME: usize = 480;
    let mut db: Vec<f32> = channels
        .iter()
        .flat_map(|c| c.as_chunks::<FRAME>().0)
        .map(|f| level(f).rms_dbfs)
        .collect();
    if db.is_empty() {
        return 1.0;
    }
    db.sort_by(f32::total_cmp);
    let p90 = db[(db.len() - 1) * 9 / 10];
    if p90 < -90.0 {
        return 1.0;
    }
    let gain_db = (SPEECH_TARGET_DBFS - p90).min(MAX_SPEECH_GAIN_DB);
    if gain_db < MIN_SPEECH_GAIN_DB {
        return 1.0;
    }
    10f32.powf(gain_db / 20.0)
}

/// Multiply by `gain`, softly limiting peaks above 0.9 so nothing clips.
pub fn apply_gain(buf: &mut [f32], gain: f32) {
    if (gain - 1.0).abs() < 1e-6 {
        return;
    }
    const KNEE: f32 = 0.9;
    for s in buf.iter_mut() {
        let x = *s * gain;
        let a = x.abs();
        *s = if a <= KNEE {
            x
        } else {
            // tanh-shaped knee: continuous at KNEE, approaches 1.0.
            x.signum() * (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh())
        };
    }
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

    fn tone(amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (i as f32 * 2.0 * std::f32::consts::PI * 220.0 / 16_000.0).sin())
            .collect()
    }

    #[test]
    fn quiet_speech_is_brought_up_and_loud_speech_left_alone() {
        // -57 dBFS RMS tone → boosted by the full 30 dB.
        let quiet = tone(0.002, 16_000);
        let g = speech_gain(&[&quiet]);
        assert!((20.0 * g.log10() - MAX_SPEECH_GAIN_DB).abs() < 0.1, "{g}");
        // -35 dBFS → raised to the target.
        let mid = tone(0.025, 16_000);
        let mut m = mid.clone();
        apply_gain(&mut m, speech_gain(&[&mid]));
        assert!((level(&m).rms_dbfs - SPEECH_TARGET_DBFS).abs() < 0.5);
        // Loud, nearly-there and silent recordings are not touched.
        assert_eq!(speech_gain(&[&tone(0.3, 16_000)]), 1.0);
        assert_eq!(speech_gain(&[&tone(0.11, 16_000)]), 1.0); // about -22 dBFS
        assert_eq!(speech_gain(&[&vec![0.0; 16_000]]), 1.0);
        assert_eq!(speech_gain(&[]), 1.0);
    }

    #[test]
    fn gain_never_clips() {
        let mut x = vec![0.5f32, -0.8, 0.95];
        apply_gain(&mut x, 10.0);
        assert!(x.iter().all(|s| s.abs() <= 1.0));
        assert!(x[0] > 0.9 && x[1] < -0.9);
    }

    #[test]
    fn interleave_roundtrip() {
        let x = vec![1i16, 2, 3, 4, 5, 6];
        assert_eq!(interleave(&deinterleave(&x, 2)), x);
    }
}
