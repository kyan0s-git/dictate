//! ONNX-backed components via sherpa-onnx: Silero VAD, pyannote-style
//! segmentation + speaker-embedding diarization, embedding extraction and
//! GTCRN / DPDFNet denoising.

use crate::vad::{SpeechSpan, Vad};
use crate::{Denoiser, DiarizeOptions, Diarizer, Embedder, SpeakerTurn, VoiceExtractor};
use dictate_core::{DictateError, Result, SpeakerId};
use std::path::Path;

fn path_str(p: &Path) -> Result<String> {
    if !p.exists() {
        return Err(DictateError::Model(format!(
            "missing model file {}",
            p.display()
        )));
    }
    Ok(p.to_string_lossy().into_owned())
}

pub struct SileroVad {
    vad: sherpa_onnx::VoiceActivityDetector,
}

impl SileroVad {
    pub fn new(model: &Path, threads: i32) -> Result<Self> {
        let cfg = sherpa_onnx::VadModelConfig {
            silero_vad: sherpa_onnx::SileroVadModelConfig {
                model: Some(path_str(model)?),
                threshold: 0.5,
                min_silence_duration: 0.25,
                min_speech_duration: 0.25,
                window_size: 512,
                max_speech_duration: 20.0,
            },
            ten_vad: Default::default(),
            sample_rate: 16_000,
            num_threads: threads,
            provider: Some("cpu".into()),
            debug: false,
        };
        let vad = sherpa_onnx::VoiceActivityDetector::create(&cfg, 60.0)
            .ok_or_else(|| DictateError::Model("failed to load Silero VAD".into()))?;
        Ok(Self { vad })
    }
}

impl Vad for SileroVad {
    fn detect(&mut self, pcm: &[f32]) -> Result<Vec<SpeechSpan>> {
        self.vad.reset();
        let mut spans = Vec::new();
        let drain = |vad: &sherpa_onnx::VoiceActivityDetector, spans: &mut Vec<SpeechSpan>| {
            while !vad.is_empty() {
                if let Some(seg) = vad.front() {
                    let start = seg.start().max(0) as usize;
                    spans.push(SpeechSpan {
                        start,
                        end: start + seg.n().max(0) as usize,
                    });
                }
                vad.pop();
            }
        };
        for chunk in pcm.chunks(512) {
            self.vad.accept_waveform(chunk);
            drain(&self.vad, &mut spans);
        }
        self.vad.flush();
        drain(&self.vad, &mut spans);
        Ok(spans)
    }
}

pub struct PyannoteDiarizer {
    inner: sherpa_onnx::OfflineSpeakerDiarization,
    base: sherpa_onnx::OfflineSpeakerDiarizationConfig,
    /// Second-stage clustering (embedder, cosine-distance threshold).
    recluster: Option<(SherpaEmbedder, f32)>,
}

impl PyannoteDiarizer {
    /// `segmentation`: pyannote segmentation ONNX; `embedding`: speaker
    /// embedding ONNX (WeSpeaker / 3D-Speaker / NeMo). With
    /// `recluster_threshold`, the first pass's turns are re-clustered in
    /// windows with the same embedding model (see [`crate::recluster`]).
    pub fn new(
        segmentation: &Path,
        embedding: &Path,
        threads: i32,
        recluster_threshold: Option<f32>,
    ) -> Result<Self> {
        let mut cfg = sherpa_onnx::OfflineSpeakerDiarizationConfig::default();
        cfg.segmentation.pyannote.model = Some(path_str(segmentation)?);
        cfg.segmentation.num_threads = threads;
        cfg.embedding.model = Some(path_str(embedding)?);
        cfg.embedding.num_threads = threads;
        let inner = sherpa_onnx::OfflineSpeakerDiarization::create(&cfg)
            .ok_or_else(|| DictateError::Model("failed to load diarization models".into()))?;
        let recluster = match recluster_threshold {
            Some(t) => Some((SherpaEmbedder::new(embedding, threads)?, t)),
            None => None,
        };
        Ok(Self {
            inner,
            base: cfg,
            recluster,
        })
    }
}

impl Diarizer for PyannoteDiarizer {
    fn id(&self) -> &str {
        "pyannote-seg+embedding"
    }

    fn diarize(&mut self, pcm: &[f32], opts: &DiarizeOptions) -> Result<Vec<SpeakerTurn>> {
        let mut cfg = self.base.clone();
        cfg.clustering.num_clusters = opts.num_speakers.map_or(-1, |n| n as i32);
        cfg.clustering.threshold = opts.threshold;
        cfg.min_duration_on = opts.min_duration_on_s;
        cfg.min_duration_off = opts.min_duration_off_s;
        self.inner.set_config(&cfg);
        let res = self
            .inner
            .process(pcm)
            .ok_or_else(|| DictateError::Inference("diarization failed".into()))?;
        let first: Vec<SpeakerTurn> = res
            .sort_by_start_time()
            .into_iter()
            .map(|s| SpeakerTurn {
                start_ms: (s.start.max(0.0) * 1000.0) as u64,
                end_ms: (s.end.max(0.0) * 1000.0) as u64,
                speaker: SpeakerId(s.speaker.max(0) as u32),
                confidence: if s.confidence > 0.0 {
                    s.confidence
                } else {
                    1.0
                },
            })
            .collect();
        match self.recluster.as_mut() {
            Some((emb, threshold)) => crate::recluster::recluster(
                &first,
                pcm,
                emb,
                *threshold,
                opts.num_speakers,
                opts.keep_overlaps,
            ),
            None => Ok(first),
        }
    }

    fn embedder(&mut self) -> Option<&mut dyn Embedder> {
        self.recluster.as_mut().map(|(e, _)| e as &mut dyn Embedder)
    }
}

pub struct SherpaEmbedder {
    inner: sherpa_onnx::SpeakerEmbeddingExtractor,
    dim: usize,
}

impl SherpaEmbedder {
    pub fn new(model: &Path, threads: i32) -> Result<Self> {
        let cfg = sherpa_onnx::SpeakerEmbeddingExtractorConfig {
            model: Some(path_str(model)?),
            num_threads: threads,
            ..Default::default()
        };
        let inner = sherpa_onnx::SpeakerEmbeddingExtractor::create(&cfg)
            .ok_or_else(|| DictateError::Model("failed to load speaker embedding model".into()))?;
        let dim = inner.dim().max(0) as usize;
        Ok(Self { inner, dim })
    }
}

impl Embedder for SherpaEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }

    fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>> {
        let stream = self
            .inner
            .create_stream()
            .ok_or_else(|| DictateError::Inference("embedding stream".into()))?;
        stream.accept_waveform(16_000, pcm);
        stream.input_finished();
        if !self.inner.is_ready(&stream) {
            return Err(DictateError::Inference(
                "utterance too short for an embedding".into(),
            ));
        }
        self.inner
            .compute(&stream)
            .ok_or_else(|| DictateError::Inference("embedding failed".into()))
    }
}

pub enum DenoiserModel<'a> {
    Gtcrn(&'a Path),
    DpdfNet(&'a Path),
}

pub struct SherpaDenoiser {
    inner: sherpa_onnx::OfflineSpeechDenoiser,
}

impl SherpaDenoiser {
    pub fn new(model: DenoiserModel<'_>, threads: i32) -> Result<Self> {
        let mut cfg = sherpa_onnx::OfflineSpeechDenoiserConfig::default();
        match model {
            DenoiserModel::Gtcrn(p) => cfg.model.gtcrn.model = Some(path_str(p)?),
            DenoiserModel::DpdfNet(p) => cfg.model.dpdfnet.model = Some(path_str(p)?),
        }
        cfg.model.num_threads = threads;
        let inner = sherpa_onnx::OfflineSpeechDenoiser::create(&cfg)
            .ok_or_else(|| DictateError::Model("failed to load denoiser".into()))?;
        Ok(Self { inner })
    }
}

impl Denoiser for SherpaDenoiser {
    fn denoise(&mut self, pcm: &[f32]) -> Result<Vec<f32>> {
        let out = self.inner.run(pcm, 16_000);
        if out.sample_rate != 16_000 {
            return Err(DictateError::Inference(format!(
                "denoiser returned {} Hz",
                out.sample_rate
            )));
        }
        Ok(out.samples)
    }
}

/// VoxLock target-speaker extraction (Apache-2.0,
/// github.com/arbazsiddiqui/voxlock) through sherpa-onnx.
///
/// sherpa-onnx takes the voice sample as a WAV path at load time, or else
/// enrolls from the loudest 3 s in the first 15 s of each input. To keep
/// audio off disk and use one loaded model for every speaker, each call
/// prepends the sample and scales the audio so the sample is the loudest
/// part, then drops the prefix and undoes the scaling.
pub struct SherpaVoiceExtractor {
    inner: sherpa_onnx::OfflineSpeechDenoiser,
}

impl SherpaVoiceExtractor {
    pub fn new(enroll: &Path, chunk: &Path, threads: i32) -> Result<Self> {
        let mut cfg = sherpa_onnx::OfflineSpeechDenoiserConfig::default();
        cfg.model.voxlock.enroll_model = Some(path_str(enroll)?);
        cfg.model.voxlock.chunk_model = Some(path_str(chunk)?);
        cfg.model.num_threads = threads;
        let inner = sherpa_onnx::OfflineSpeechDenoiser::create(&cfg)
            .ok_or_else(|| DictateError::Model("failed to load voice extractor".into()))?;
        if inner.sample_rate() != 16_000 {
            return Err(DictateError::Model(format!(
                "voice extractor runs at {} Hz",
                inner.sample_rate()
            )));
        }
        Ok(Self { inner })
    }
}

/// RMS of the loudest `win`-sample window (hop `win / 4`).
fn loudest_rms(x: &[f32], win: usize) -> f32 {
    let win = win.clamp(1, x.len().max(1));
    let hop = (win / 4).max(1);
    let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt();
    (0..=x.len().saturating_sub(win))
        .step_by(hop)
        .map(|a| rms(&x[a..(a + win).min(x.len())]))
        .fold(0.0, f32::max)
}

/// Gain for `audio` so its loudest 3 s is half as loud as the sample's.
fn region_gain(sample: &[f32], audio: &[f32]) -> f32 {
    let three_s = 48_000;
    let s = loudest_rms(sample, three_s);
    let a = loudest_rms(audio, three_s);
    if a <= f32::EPSILON || s <= f32::EPSILON {
        return 1.0;
    }
    (0.5 * s / a).min(1.0)
}

impl VoiceExtractor for SherpaVoiceExtractor {
    fn extract(&mut self, sample: &[f32], audio: &[f32]) -> Result<Vec<f32>> {
        if (sample.len() as u64) < crate::VOICE_SAMPLE_MS * 16 {
            return Err(DictateError::Inference(
                "voice sample shorter than 3 s".into(),
            ));
        }
        let gain = region_gain(sample, audio);
        // 0.2 s of silence keeps the sample and the audio apart.
        let gap = 3_200;
        let mut input = Vec::with_capacity(sample.len() + gap + audio.len());
        input.extend_from_slice(sample);
        input.extend(std::iter::repeat_n(0.0, gap));
        input.extend(audio.iter().map(|x| x * gain));
        let out = self.inner.run(&input, 16_000);
        if out.sample_rate != 16_000 {
            return Err(DictateError::Inference(format!(
                "voice extractor returned {} Hz",
                out.sample_rate
            )));
        }
        let skip = sample.len() + gap;
        let mut y: Vec<f32> = out
            .samples
            .get(skip..)
            .unwrap_or(&[])
            .iter()
            .map(|x| x / gain)
            .collect();
        y.resize(audio.len(), 0.0);
        Ok(y)
    }
}

#[cfg(test)]
mod extractor_tests {
    use super::*;

    #[test]
    fn audio_is_scaled_below_the_sample() {
        let sample = vec![0.2f32; 48_000];
        let loud = vec![0.8f32; 96_000];
        assert!((region_gain(&sample, &loud) - 0.125).abs() < 1e-4);
        let quiet = vec![0.05f32; 96_000];
        assert_eq!(region_gain(&sample, &quiet), 1.0);
        assert_eq!(region_gain(&sample, &[]), 1.0);
    }
}
