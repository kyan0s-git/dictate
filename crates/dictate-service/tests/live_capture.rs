//! Live capture through a real audio stack: a tone is played into an audio
//! device in real time while the app's capture loop records it through cpal.
//! Runs only with `--features capture` and
//!   DICTATE_TEST_CAPTURE_DEVICE=<cpal device name to record>
//!   DICTATE_TEST_PLAY=<player command, `{}` = WAV path, e.g. `paplay -d meeting {}`>
//! CI sets these up with a PulseAudio null sink (see `.github/workflows/ci.yml`);
//! `crates/dictate-bench/eval/record-linux.sh` does the same for the full eval.
#![cfg(feature = "capture")]

use dictate_audio::spool;
use dictate_core::{DictateError, Result, SessionState};
use dictate_crypto::Key;
use dictate_service::capture_loop::{start, Sources};
use dictate_service::Service;
use dictate_worker::paths::AppPaths;
use std::sync::Arc;
use std::time::Duration;

const TONE_HZ: f32 = 440.0;
const TONE_SECS: f32 = 3.0;

fn write_tone_wav(path: &std::path::Path, rate: u32) -> Result<()> {
    let n = (rate as f32 * TONE_SECS) as usize;
    let mut b = Vec::with_capacity(44 + n * 2);
    let data_len = (n * 2) as u32;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let s = (i as f32 * TONE_HZ * std::f32::consts::TAU / rate as f32).sin() * 0.4;
        b.extend_from_slice(&((s * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, b)?;
    Ok(())
}

/// Frequency of a pure tone: rising zero crossings, interpolated to a
/// fraction of a sample, over the span from the first to the last one.
fn zero_crossing_hz(x: &[i16], rate: u32) -> f32 {
    let at: Vec<f64> = x
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0 && w[1] >= 0)
        .map(|(i, w)| {
            let (a, b) = (f64::from(w[0]), f64::from(w[1]));
            i as f64 + -a / (b - a)
        })
        .collect();
    match (at.first(), at.last()) {
        (Some(f), Some(l)) if at.len() > 1 => {
            ((at.len() - 1) as f64 * f64::from(rate) / (l - f)) as f32
        }
        _ => 0.0,
    }
}

#[test]
fn records_a_tone_through_the_audio_stack() -> Result<()> {
    let (Ok(device), Ok(play)) = (
        std::env::var("DICTATE_TEST_CAPTURE_DEVICE"),
        std::env::var("DICTATE_TEST_PLAY"),
    ) else {
        eprintln!("DICTATE_TEST_CAPTURE_DEVICE / DICTATE_TEST_PLAY not set; skipping");
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path());
    paths.ensure()?;
    let svc = Arc::new(Service::open(paths.clone(), Key::generate())?);
    let ws = svc.store()?.ensure_default_workspace()?.id;
    let wav = tmp.path().join("tone.wav");
    write_tone_wav(&wav, 48_000)?;

    let h = start(
        svc.clone(),
        ws,
        "live capture test".into(),
        Sources {
            mic: Some(Some(device)),
            system: None,
        },
        None,
        |_| {},
        |_| {},
    )?;
    let wav_s = wav.to_string_lossy();
    let parts: Vec<String> = play
        .split_whitespace()
        .map(|p| p.replace("{}", &wav_s))
        .collect();
    let (cmd, args) = parts
        .split_first()
        .ok_or_else(|| DictateError::Internal("empty DICTATE_TEST_PLAY".into()))?;
    let t = std::time::Instant::now();
    let status = std::process::Command::new(cmd).args(args).status()?;
    let played = t.elapsed().as_secs_f32();
    assert!(status.success(), "player failed: {status}");
    assert!(
        played >= TONE_SECS * 0.9,
        "player returned after {played:.2} s: not real time"
    );
    std::thread::sleep(Duration::from_millis(700));
    let id = h.stop()?;

    let row = svc.store()?.session(id)?;
    assert_eq!(row.state, SessionState::Finalizing);
    let key = svc.store()?.session_key(id)?;
    let (hdr, chans) = spool::read_timeline(&paths.spool(id), &key)?;
    assert_eq!(hdr.channels, 1);
    let rate = hdr.rate;
    let x = &chans[0];
    let secs = x.len() as f32 / rate as f32;
    // Recorded wall-clock time: the tone plus start-up and the 0.7 s tail.
    assert!(
        (TONE_SECS..TONE_SECS + 3.0).contains(&secs),
        "recorded {secs:.2} s"
    );
    // The loud part is the tone, about TONE_SECS long, at TONE_HZ.
    let frame = rate as usize / 50;
    let loud: Vec<usize> = x
        .chunks(frame)
        .enumerate()
        .filter(|(_, c)| {
            let rms =
                (c.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / c.len() as f64).sqrt();
            rms > 2_000.0
        })
        .map(|(i, _)| i)
        .collect();
    let loud_s = loud.len() as f32 / 50.0;
    assert!(
        (TONE_SECS - 0.3..=TONE_SECS + 0.3).contains(&loud_s),
        "tone lasted {loud_s:.2} s"
    );
    let (a, z) = (
        loud.first().copied().unwrap_or(0) * frame,
        (loud.last().copied().unwrap_or(0) + 1) * frame,
    );
    // Middle of the tone only: edges are ramps through the high-pass.
    let mid = &x[a..z.min(x.len())];
    let q = mid.len() / 6;
    let hz = zero_crossing_hz(&mid[q..mid.len() - q], rate);
    eprintln!("recorded {secs:.2} s, tone {loud_s:.2} s at {hz:.1} Hz");
    assert!((hz - TONE_HZ).abs() < 5.0, "recorded {hz:.1} Hz");
    Ok(())
}
