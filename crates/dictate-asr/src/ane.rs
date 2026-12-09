//! Transcription on the Apple Neural Engine through the `dictate-ane`
//! helper (design: power-efficient processing §3).
//!
//! The helper is a small Swift program built on FluidAudio that runs the
//! Core ML conversion of Parakeet TDT 0.6B v3. It is spoken to over its
//! stdin/stdout:
//!
//! * every frame is a little-endian `u32` header length, a JSON header, and
//!   then, when the header is a `transcribe` request, `n_samples` 16 kHz mono
//!   samples as little-endian `f32` (audio never touches the disk);
//! * `hello {models_dir}` → `ready {model_id, compute_units}`;
//!   `transcribe {offset_ms, n_samples}` + PCM → `result {tokens, timestamps,
//!   text, duration}` or `error {message}`; `shutdown`.
//!
//! Tokens are the model's raw SentencePiece pieces, so words are built by
//! the same [`tokens_to_words`] as the ONNX path.

use crate::tokens::tokens_to_words;
use crate::{AsrEngine, DecodeOptions};
use dictate_core::{DictateError, Result, Word};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Name of the helper binary, shipped next to the worker on Apple Silicon.
pub const HELPER_NAME: &str = "dictate-ane";

/// Largest JSON header accepted from the helper.
const MAX_HEADER: u32 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelperRequest {
    Hello { models_dir: String },
    Transcribe { offset_ms: u64, n_samples: usize },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelperReply {
    Ready {
        model_id: String,
        /// What Core ML was asked to use, e.g. "cpuAndNeuralEngine".
        compute_units: String,
    },
    Result {
        tokens: Vec<String>,
        /// Start time of each token, seconds from the chunk start.
        timestamps: Vec<f32>,
        text: String,
        /// Seconds of audio decoded.
        duration: f32,
    },
    Error {
        message: String,
    },
}

fn ipc(e: impl std::fmt::Display) -> DictateError {
    DictateError::Inference(format!("Neural Engine helper: {e}"))
}

/// Write one frame: header, then `pcm` (if any) as little-endian f32.
pub fn write_frame<W: Write, T: Serialize>(
    w: &mut W,
    header: &T,
    pcm: Option<&[f32]>,
) -> Result<()> {
    let body = serde_json::to_vec(header).map_err(ipc)?;
    let len = u32::try_from(body.len()).map_err(|_| ipc("header too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    if let Some(pcm) = pcm {
        let mut bytes = Vec::with_capacity(pcm.len() * 4);
        for s in pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        w.write_all(&bytes)?;
    }
    w.flush()?;
    Ok(())
}

/// Read one frame header. `Ok(None)` on a clean end of stream.
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> Result<Option<T>> {
    let mut lb = [0u8; 4];
    match r.read_exact(&mut lb) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(lb);
    if len > MAX_HEADER {
        return Err(ipc("reply too large"));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(ipc)
}

/// Read `n` little-endian f32 samples (the helper side of a request).
pub fn read_pcm<R: Read>(r: &mut R, n: usize) -> Result<Vec<f32>> {
    let mut bytes = vec![0u8; n * 4];
    r.read_exact(&mut bytes)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

pub struct AneAsr {
    id: String,
    compute_units: String,
    tx: Box<dyn Write + Send>,
    rx: Box<dyn Read + Send>,
    child: Option<Child>,
}

impl AneAsr {
    /// The helper next to `exe` (the worker), if it was shipped.
    pub fn helper_beside(exe: &Path) -> Option<PathBuf> {
        let p = exe.parent()?.join(HELPER_NAME);
        p.is_file().then_some(p)
    }

    /// Start the helper and load the Core ML model from `models_dir`.
    pub fn spawn(helper: &Path, models_dir: &Path) -> Result<Self> {
        let mut child = Command::new(helper)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ipc(format!("start: {e}")))?;
        let tx = child.stdin.take().ok_or_else(|| ipc("stdin"))?;
        let rx = child.stdout.take().ok_or_else(|| ipc("stdout"))?;
        let mut me = Self::connect(
            Box::new(BufWriter::new(tx)),
            Box::new(BufReader::new(rx)),
            models_dir,
        )?;
        me.child = Some(child);
        Ok(me)
    }

    /// Say hello over an existing pair of streams (tests use in-process pipes).
    pub fn connect(
        mut tx: Box<dyn Write + Send>,
        mut rx: Box<dyn Read + Send>,
        models_dir: &Path,
    ) -> Result<Self> {
        write_frame(
            &mut tx,
            &HelperRequest::Hello {
                models_dir: models_dir.to_string_lossy().into_owned(),
            },
            None,
        )?;
        match read_frame::<_, HelperReply>(&mut rx)? {
            Some(HelperReply::Ready {
                model_id,
                compute_units,
            }) => Ok(Self {
                id: model_id,
                compute_units,
                tx,
                rx,
                child: None,
            }),
            Some(HelperReply::Error { message }) => Err(ipc(message)),
            other => Err(ipc(format!("unexpected reply {other:?}"))),
        }
    }

    pub fn compute_units(&self) -> &str {
        &self.compute_units
    }
}

impl AsrEngine for AneAsr {
    fn id(&self) -> &str {
        &self.id
    }
    // Same model as the ONNX Parakeet: the same chunking applies.
    fn max_chunk_secs(&self) -> f32 {
        60.0
    }
    fn prefers_single_speaker_chunks(&self) -> bool {
        true
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        offset_ms: u64,
        _opts: &DecodeOptions,
    ) -> Result<Vec<Word>> {
        if pcm.iter().any(|s| !s.is_finite()) {
            return Err(DictateError::Inference("non-finite audio".into()));
        }
        if pcm.is_empty() {
            return Ok(Vec::new());
        }
        write_frame(
            &mut self.tx,
            &HelperRequest::Transcribe {
                offset_ms,
                n_samples: pcm.len(),
            },
            Some(pcm),
        )?;
        match read_frame::<_, HelperReply>(&mut self.rx)? {
            Some(HelperReply::Result {
                tokens,
                timestamps,
                text,
                duration,
            }) => {
                let dur = if duration > 0.0 {
                    duration
                } else {
                    pcm.len() as f32 / 16_000.0
                };
                Ok(tokens_to_words(
                    &tokens,
                    Some(&timestamps),
                    dur,
                    offset_ms,
                    &text,
                ))
            }
            Some(HelperReply::Error { message }) => Err(ipc(message)),
            Some(other) => Err(ipc(format!("unexpected reply {other:?}"))),
            None => Err(ipc("exited")),
        }
    }
}

impl Drop for AneAsr {
    fn drop(&mut self) {
        let _ = write_frame(&mut self.tx, &HelperRequest::Shutdown, None);
        if let Some(mut c) = self.child.take() {
            // Give it a moment to exit cleanly, then make sure it is gone.
            for _ in 0..20 {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

type MakeEngine = Box<dyn FnOnce() -> Result<Box<dyn AsrEngine>> + Send>;

/// The Neural Engine first; if it fails, the rest of the job (and every
/// later one in this worker) runs on the fallback, which is built only then.
/// The failure is recorded in `failed` so the app can say so (fail visible).
pub struct FailoverAsr {
    primary: Option<Box<dyn AsrEngine>>,
    make_fallback: Option<MakeEngine>,
    fallback: Option<Box<dyn AsrEngine>>,
    failed: Arc<AtomicBool>,
    id: String,
}

impl FailoverAsr {
    pub fn new(primary: Box<dyn AsrEngine>, make_fallback: MakeEngine) -> Self {
        let id = primary.id().to_string();
        Self {
            primary: Some(primary),
            make_fallback: Some(make_fallback),
            fallback: None,
            failed: Arc::new(AtomicBool::new(false)),
            id,
        }
    }

    /// Set once the primary engine has failed.
    pub fn failed_flag(&self) -> Arc<AtomicBool> {
        self.failed.clone()
    }

    fn switch(&mut self) -> Result<&mut Box<dyn AsrEngine>> {
        self.primary = None;
        self.failed.store(true, Ordering::Relaxed);
        if self.fallback.is_none() {
            let make = self
                .make_fallback
                .take()
                .ok_or_else(|| DictateError::Model("no fallback speech recogniser".into()))?;
            let f = make()?;
            self.id = f.id().to_string();
            self.fallback = Some(f);
        }
        self.fallback
            .as_mut()
            .ok_or_else(|| DictateError::Model("no fallback speech recogniser".into()))
    }
}

impl AsrEngine for FailoverAsr {
    fn id(&self) -> &str {
        &self.id
    }
    fn max_chunk_secs(&self) -> f32 {
        self.primary
            .as_ref()
            .or(self.fallback.as_ref())
            .map_or(60.0, |e| e.max_chunk_secs())
    }
    fn has_word_timestamps(&self) -> bool {
        self.primary
            .as_ref()
            .or(self.fallback.as_ref())
            .is_none_or(|e| e.has_word_timestamps())
    }
    fn prefers_single_speaker_chunks(&self) -> bool {
        self.primary
            .as_ref()
            .or(self.fallback.as_ref())
            .is_none_or(|e| e.prefers_single_speaker_chunks())
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        offset_ms: u64,
        opts: &DecodeOptions,
    ) -> Result<Vec<Word>> {
        if let Some(p) = self.primary.as_mut() {
            match p.transcribe(pcm, offset_ms, opts) {
                Ok(w) => return Ok(w),
                Err(e) => {
                    tracing::warn!(code = %e.code(), error = %e, "Neural Engine transcription failed; continuing on the CPU");
                }
            }
        }
        self.switch()?.transcribe(pcm, offset_ms, opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::ScriptedEngine;

    /// A helper that answers like `dictate-ane`: a token per 0.5 s of audio.
    fn fake_helper(
        mut rx: impl Read,
        mut tx: impl Write,
        fail_on_call: Option<usize>,
    ) -> Result<()> {
        let mut calls = 0;
        while let Some(req) = read_frame::<_, HelperRequest>(&mut rx)? {
            match req {
                HelperRequest::Hello { .. } => write_frame(
                    &mut tx,
                    &HelperReply::Ready {
                        model_id: "parakeet-tdt-0.6b-v3-coreml".into(),
                        compute_units: "cpuAndNeuralEngine".into(),
                    },
                    None,
                )?,
                HelperRequest::Transcribe { n_samples, .. } => {
                    let pcm = read_pcm(&mut rx, n_samples)?;
                    calls += 1;
                    if Some(calls) == fail_on_call {
                        return Ok(()); // crash: close the pipe
                    }
                    let secs = pcm.len() as f32 / 16_000.0;
                    write_frame(
                        &mut tx,
                        &HelperReply::Result {
                            tokens: vec![
                                "▁in".into(),
                                "▁the".into(),
                                "▁".into(),
                                "9".into(),
                                "0".into(),
                                "s".into(),
                            ],
                            timestamps: vec![0.0, 0.2, 0.4, 0.4, 0.5, 0.6],
                            text: "in the 90s".into(),
                            duration: secs,
                        },
                        None,
                    )?;
                }
                HelperRequest::Shutdown => break,
            }
        }
        Ok(())
    }

    fn connect(
        fail_on_call: Option<usize>,
    ) -> Result<(AneAsr, std::thread::JoinHandle<Result<()>>)> {
        let (to_helper_r, to_helper_w) = std::io::pipe()?;
        let (from_helper_r, from_helper_w) = std::io::pipe()?;
        let h = std::thread::spawn(move || fake_helper(to_helper_r, from_helper_w, fail_on_call));
        let e = AneAsr::connect(
            Box::new(to_helper_w),
            Box::new(BufReader::new(from_helper_r)),
            Path::new("/models/parakeet-tdt-0.6b-v3-coreml"),
        )?;
        Ok((e, h))
    }

    #[test]
    fn frames_round_trip_with_pcm() -> Result<()> {
        let mut buf = Vec::new();
        let pcm = [0.5f32, -0.25, 1.0];
        write_frame(
            &mut buf,
            &HelperRequest::Transcribe {
                offset_ms: 7,
                n_samples: 3,
            },
            Some(&pcm),
        )?;
        let mut r = &buf[..];
        assert_eq!(
            read_frame::<_, HelperRequest>(&mut r)?,
            Some(HelperRequest::Transcribe {
                offset_ms: 7,
                n_samples: 3
            })
        );
        assert_eq!(read_pcm(&mut r, 3)?, pcm.to_vec());
        assert_eq!(read_frame::<_, HelperRequest>(&mut r)?, None);
        Ok(())
    }

    #[test]
    fn words_come_from_the_shared_token_mapping() -> Result<()> {
        let (mut e, h) = connect(None)?;
        assert_eq!(e.id(), "parakeet-tdt-0.6b-v3-coreml");
        assert_eq!(e.compute_units(), "cpuAndNeuralEngine");
        assert!(e.prefers_single_speaker_chunks());
        let words = e.transcribe(&vec![0.0; 16_000], 10_000, &DecodeOptions::default())?;
        let t: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(t, vec!["in", "the", "90s"]);
        assert_eq!(words[1].start_ms, 10_200);
        assert!(e
            .transcribe(&[f32::NAN], 0, &DecodeOptions::default())
            .is_err());
        drop(e);
        h.join().map_err(|_| ipc("helper thread"))??;
        Ok(())
    }

    #[test]
    fn a_failed_helper_hands_over_to_the_cpu_engine() -> Result<()> {
        let (e, _h) = connect(Some(2))?;
        let mut f = FailoverAsr::new(
            Box::new(e),
            Box::new(|| Ok(Box::new(ScriptedEngine::words_per_second(2.0)) as Box<dyn AsrEngine>)),
        );
        let failed = f.failed_flag();
        let opts = DecodeOptions::default();
        assert_eq!(f.transcribe(&vec![0.0; 16_000], 0, &opts)?.len(), 3);
        assert!(!failed.load(Ordering::Relaxed));
        // The helper dies on its second request: the chunk is redone on the
        // fallback, and so is everything after it.
        assert!(!f.transcribe(&vec![0.1; 32_000], 0, &opts)?.is_empty());
        assert!(failed.load(Ordering::Relaxed));
        assert_ne!(f.id(), "parakeet-tdt-0.6b-v3-coreml");
        assert!(!f.transcribe(&vec![0.1; 16_000], 0, &opts)?.is_empty());
        Ok(())
    }
}
