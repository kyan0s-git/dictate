//! Clean-up for listening: a copy of the recording that is easier to hear,
//! made once when a session is processed. The transcriber always gets the
//! original (SPEC §5.3: enhancement can hurt recognition).
//!
//! The chain is cheap enough to run on battery:
//!
//! 1. high-pass at 80 Hz: rumble, desk knocks, handling noise;
//! 2. a speech denoiser where one is installed (GTCRN, about half a
//!    megabyte): typing, fans, room noise, some background chatter and
//!    music under a voice;
//! 3. speech levelling: quiet or far-away speakers are brought up and loud
//!    ones down, towards one listening level, without lifting the noise
//!    floor in pauses;
//! 4. a peak limiter, so a sudden loud sound (a sound effect in a video,
//!    a dropped object) cannot blast.

use crate::dsp::HighPass;

const RATE: usize = 16_000;
/// Levelling works on 20 ms blocks.
const BLOCK: usize = RATE / 50;

#[derive(Debug, Clone, Copy)]
pub struct EnhanceOptions {
    /// Speech level to aim for (dBFS RMS).
    pub target_dbfs: f32,
    /// Most a quiet speaker is raised (dB).
    pub max_boost_db: f32,
    /// Most a loud passage is lowered (dB).
    pub max_cut_db: f32,
    /// Pauses are never raised above this level (dBFS).
    pub noise_ceiling_dbfs: f32,
    /// Peak ceiling (linear).
    pub ceiling: f32,
}

impl Default for EnhanceOptions {
    fn default() -> Self {
        Self {
            target_dbfs: -20.0,
            max_boost_db: 24.0,
            max_cut_db: 12.0,
            noise_ceiling_dbfs: -50.0,
            ceiling: 0.89,
        }
    }
}

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

/// A denoiser over a piece of audio; `None` keeps the piece as it was.
pub type DenoiseFn<'a> = &'a mut dyn FnMut(&[f32]) -> Option<Vec<f32>>;

fn from_db(d: f32) -> f32 {
    10f32.powf(d / 20.0)
}

/// Run `denoise` over `x` in 30 s pieces that overlap by 0.5 s and are
/// cross-faded, so memory stays flat on long recordings and the joins are
/// inaudible. A piece the denoiser returns at the wrong length is kept as
/// it was.
pub fn denoise_chunked(x: &[f32], denoise: &mut dyn FnMut(&[f32]) -> Option<Vec<f32>>) -> Vec<f32> {
    let piece = 30 * RATE;
    let fade = RATE / 2;
    if x.len() <= piece {
        return denoise(x)
            .filter(|y| y.len() == x.len())
            .unwrap_or_else(|| x.to_vec());
    }
    let mut out = vec![0.0f32; x.len()];
    let mut start = 0usize;
    let mut prev_end = 0usize;
    while start < x.len() {
        let end = (start + piece).min(x.len());
        let src = &x[start..end];
        let y = denoise(src)
            .filter(|y| y.len() == src.len())
            .unwrap_or_else(|| src.to_vec());
        for (i, v) in y.iter().enumerate() {
            let at = start + i;
            if at < prev_end {
                // Cross-fade with the previous piece's tail.
                let t = (at - start) as f32 / (prev_end - start).max(1) as f32;
                out[at] = out[at] * (1.0 - t) + v * t;
            } else {
                out[at] = *v;
            }
        }
        prev_end = end;
        if end == x.len() {
            break;
        }
        start = end - fade;
    }
    out
}

/// Bring speech towards one level (see the module docs).
pub fn level_speech(x: &mut [f32], o: &EnhanceOptions) {
    let n_blocks = x.len().div_ceil(BLOCK);
    if n_blocks == 0 {
        return;
    }
    let block_db: Vec<f32> = x
        .chunks(BLOCK)
        .map(|b| db((b.iter().map(|v| v * v).sum::<f32>() / b.len() as f32).sqrt()))
        .collect();
    // Noise floor: the quietest tenth of the recording.
    let mut sorted = block_db.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let speech: Vec<bool> = block_db
        .iter()
        .map(|d| *d > floor + 10.0 && *d > -70.0)
        .collect();

    // Speech loudness over ±200 ms, from speech blocks only.
    let half = 10usize;
    let mut want = vec![0.0f32; n_blocks];
    let mut last = 0.0f32;
    for i in 0..n_blocks {
        let lo = i.saturating_sub(half);
        let hi = (i + half + 1).min(n_blocks);
        let (sum, k) = (lo..hi)
            .filter(|j| speech[*j])
            .fold((0.0f32, 0usize), |(s, k), j| {
                (s + from_db(block_db[j]).powi(2), k + 1)
            });
        let g = if k > 0 {
            let loud = db((sum / k as f32).sqrt());
            (o.target_dbfs - loud).clamp(-o.max_cut_db, o.max_boost_db)
        } else {
            last
        };
        // In real pauses (no speech within 300 ms), never lift the noise
        // above the ceiling. Gaps between words keep the speech gain.
        let near = (i.saturating_sub(15)..(i + 16).min(n_blocks)).any(|j| speech[j]);
        let g = if near {
            g
        } else {
            g.min(o.noise_ceiling_dbfs - block_db[i]).max(-o.max_cut_db)
        };
        want[i] = g;
        last = g;
    }
    // Smooth: gain falls fast (30 ms) and rises slowly (300 ms).
    let fall = 1.0 - (-1.0f32 / 1.5).exp();
    let rise = 1.0 - (-1.0f32 / 15.0).exp();
    let mut g = want[0];
    let mut smooth = Vec::with_capacity(n_blocks);
    for w in &want {
        let k = if *w < g { fall } else { rise };
        g += (w - g) * k;
        smooth.push(g);
    }
    // Apply per sample, interpolating between block centres.
    for (i, s) in x.iter_mut().enumerate() {
        let pos = i as f32 / BLOCK as f32 - 0.5;
        let a = pos.floor().clamp(0.0, (n_blocks - 1) as f32) as usize;
        let b = (a + 1).min(n_blocks - 1);
        let t = (pos - a as f32).clamp(0.0, 1.0);
        *s *= from_db(smooth[a] * (1.0 - t) + smooth[b] * t);
    }
}

/// Peak limiter: instant attack, 80 ms release.
pub fn limit(x: &mut [f32], ceiling: f32) {
    let release = 1.0 - (-1.0f32 / (0.08 * RATE as f32)).exp();
    let mut gain = 1.0f32;
    for s in x.iter_mut() {
        let need = if s.abs() * gain > ceiling {
            ceiling / s.abs()
        } else {
            1.0
        };
        gain = if need < gain {
            need
        } else {
            gain + (need - gain) * release
        };
        *s = (*s * gain).clamp(-ceiling, ceiling);
    }
}

/// The listening copy of `x` (16 kHz mono).
pub fn enhance(x: &[f32], denoise: Option<DenoiseFn<'_>>, o: &EnhanceOptions) -> Vec<f32> {
    let mut y = x.to_vec();
    HighPass::new(80.0, RATE as f32).process(&mut y);
    if let Some(d) = denoise {
        y = denoise_chunked(&y, d);
    }
    level_speech(&mut y, o);
    limit(&mut y, o.ceiling);
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, amp: f32, secs: f32) -> Vec<f32> {
        (0..(secs * RATE as f32) as usize)
            .map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin())
            .collect()
    }

    /// Syllable-like bursts: 200 ms of a 220 Hz voice, 100 ms gaps.
    fn speechy(amp: f32, secs: f32) -> Vec<f32> {
        tone(220.0, amp, secs)
            .into_iter()
            .enumerate()
            .map(|(i, v)| if (i / 1600) % 3 == 2 { v * 0.05 } else { v })
            .collect()
    }

    fn rms_db(x: &[f32]) -> f32 {
        db((x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt())
    }

    #[test]
    fn a_far_away_speaker_is_brought_up_without_lifting_the_pauses() {
        // 4 s of quiet speech (about -43 dBFS), 4 s of near-silence.
        let mut x = speechy(0.01, 4.0);
        x.extend(tone(1000.0, 0.0003, 4.0));
        let y = enhance(&x, None, &EnhanceOptions::default());
        let speech = rms_db(&y[RATE..3 * RATE]);
        let pause = rms_db(&y[5 * RATE..7 * RATE]);
        assert!((speech - -20.0).abs() < 4.0, "speech at {speech:.1} dBFS");
        assert!(pause < -48.0, "pause lifted to {pause:.1} dBFS");
    }

    #[test]
    fn a_loud_speaker_and_a_sudden_bang_are_brought_down() {
        let mut x = speechy(0.5, 3.0);
        // A sound effect: a full-scale burst.
        x.extend(tone(3000.0, 1.0, 0.3));
        x.extend(speechy(0.5, 2.0));
        let y = enhance(&x, None, &EnhanceOptions::default());
        assert!(y.iter().all(|v| v.abs() <= 0.89 + 1e-6));
        let speech = rms_db(&y[RATE..2 * RATE]);
        assert!(speech < -14.0, "loud speech left at {speech:.1} dBFS");
    }

    #[test]
    fn rumble_is_removed() {
        let mut x = tone(30.0, 0.3, 2.0);
        HighPass::new(80.0, RATE as f32).process(&mut x);
        assert!(rms_db(&x[RATE..]) < db(0.3 / 2f32.sqrt()) - 12.0);
    }

    #[test]
    fn long_audio_is_denoised_in_cross_faded_pieces() {
        let x: Vec<f32> = (0..(75 * RATE))
            .map(|i| ((i % 97) as f32 - 48.0) / 480.0)
            .collect();
        let mut calls = 0;
        let mut halve = |p: &[f32]| {
            calls += 1;
            Some(p.iter().map(|v| v * 0.5).collect())
        };
        let y = denoise_chunked(&x, &mut halve);
        assert_eq!(y.len(), x.len());
        assert_eq!(calls, 3);
        // Uniform processing, so the joins are seamless.
        assert!(x.iter().zip(&y).all(|(a, b)| (a * 0.5 - b).abs() < 1e-5));
        // A failing denoiser leaves the audio as it was.
        let mut fail = |_: &[f32]| None;
        assert_eq!(denoise_chunked(&x[..RATE], &mut fail), x[..RATE].to_vec());
    }
}
