//! Smoke test against real ONNX models. Runs only with `--features sherpa`
//! and `DICTATE_TEST_MODELS=<dir>` containing:
//!   moonshine-tiny/{preprocess.onnx,encode.int8.onnx,uncached_decode.int8.onnx,cached_decode.int8.onnx,tokens.txt,0.wav}
//!   vad/silero_vad.onnx  seg/model.onnx  emb/emb.onnx
#![cfg(feature = "sherpa")]

use dictate_asr::sherpa::{ModelFiles, SherpaAsr};
use dictate_asr::AsrEngine;
use dictate_core::Result;
use dictate_diar::sherpa::{PyannoteDiarizer, SileroVad};
use dictate_diar::vad::Vad;
use dictate_diar::{DiarizeOptions, Diarizer};
use std::path::PathBuf;

fn read_wav_16k_mono(p: &std::path::Path) -> Vec<f32> {
    let b = std::fs::read(p).unwrap_or_default();
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        if id == b"data" {
            return b[i + 8..(i + 8 + len).min(b.len())]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                .collect();
        }
        i += 8 + len;
    }
    Vec::new()
}

#[test]
fn moonshine_vad_and_diarization_on_real_audio() -> Result<()> {
    let Some(dir) = std::env::var_os("DICTATE_TEST_MODELS").map(PathBuf::from) else {
        eprintln!("DICTATE_TEST_MODELS not set; skipping");
        return Ok(());
    };
    let m = dir.join("moonshine-tiny");
    let files = ModelFiles::Moonshine {
        preprocessor: Some(m.join("preprocess.onnx")),
        encoder: m.join("encode.int8.onnx"),
        uncached_decoder: Some(m.join("uncached_decode.int8.onnx")),
        cached_decoder: Some(m.join("cached_decode.int8.onnx")),
        merged_decoder: None,
    };
    let mut asr = SherpaAsr::new(
        "moonshine-tiny-en",
        &files,
        &m.join("tokens.txt"),
        2,
        "cpu",
        None,
    )?;
    let pcm = read_wav_16k_mono(&m.join("0.wav"));
    assert!(pcm.len() > 16_000);

    let mut vad = SileroVad::new(&dir.join("vad/silero_vad.onnx"), 1)?;
    let spans = vad.detect(&pcm)?;
    assert!(!spans.is_empty(), "silero found speech");

    let words = asr.transcribe(&pcm, 0, &Default::default())?;
    let text = words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!("transcript: {text}");
    assert!(words.len() >= 5, "got: {text}");
    assert!(words.windows(2).all(|w| w[0].start_ms <= w[1].start_ms));

    let mut diar = PyannoteDiarizer::new(
        &dir.join("seg/model.onnx"),
        &dir.join("emb/emb.onnx"),
        2,
        None,
    )?;
    let turns = diar.diarize(&pcm, &DiarizeOptions::default())?;
    eprintln!("turns: {turns:?}");
    assert!(!turns.is_empty());
    Ok(())
}
