//! sherpa-onnx offline recognizers. Used for both passes: live captions run
//! VAD-segmented decoding with a small Moonshine model; the final pass runs
//! Parakeet TDT (NeMo transducer), Whisper, or Qwen3-ASR.

use crate::tokens::tokens_to_words;
use crate::{AsrEngine, DecodeOptions};
use dictate_core::{DictateError, Result, Word};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub enum ModelFiles {
    /// Moonshine (v1/v2) ONNX export.
    Moonshine {
        preprocessor: Option<PathBuf>,
        encoder: PathBuf,
        uncached_decoder: Option<PathBuf>,
        cached_decoder: Option<PathBuf>,
        merged_decoder: Option<PathBuf>,
    },
    /// NeMo transducer (Parakeet TDT 0.6B v2/v3).
    NemoTransducer {
        encoder: PathBuf,
        decoder: PathBuf,
        joiner: PathBuf,
    },
    Whisper {
        encoder: PathBuf,
        decoder: PathBuf,
    },
    NemoCtc {
        model: PathBuf,
    },
}

fn p(path: &Path) -> Result<String> {
    if !path.exists() {
        return Err(DictateError::Model(format!(
            "missing model file {}",
            path.display()
        )));
    }
    Ok(path.to_string_lossy().into_owned())
}

fn opt(path: &Option<PathBuf>) -> Result<Option<String>> {
    path.as_deref().map(p).transpose()
}

pub struct SherpaAsr {
    id: String,
    recognizer: sherpa_onnx::OfflineRecognizer,
    max_chunk_s: f32,
    timestamps: bool,
    single_speaker: bool,
    supports_hotwords: bool,
}

impl SherpaAsr {
    pub fn new(
        id: impl Into<String>,
        files: &ModelFiles,
        tokens: &Path,
        threads: i32,
        provider: &str,
        language: Option<&str>,
    ) -> Result<Self> {
        let mut cfg = sherpa_onnx::OfflineRecognizerConfig::default();
        let mc = &mut cfg.model_config;
        mc.tokens = Some(p(tokens)?);
        mc.num_threads = threads;
        mc.provider = Some(provider.to_string());
        let (max_chunk_s, supports_hotwords, timestamps, single_speaker) = match files {
            ModelFiles::Moonshine {
                preprocessor,
                encoder,
                uncached_decoder,
                cached_decoder,
                merged_decoder,
            } => {
                mc.moonshine.preprocessor = opt(preprocessor)?;
                mc.moonshine.encoder = Some(p(encoder)?);
                mc.moonshine.uncached_decoder = opt(uncached_decoder)?;
                mc.moonshine.cached_decoder = opt(cached_decoder)?;
                mc.moonshine.merged_decoder = opt(merged_decoder)?;
                // Moonshine is an encoder-decoder without token timestamps.
                (20.0, false, false, false)
            }
            ModelFiles::NemoTransducer {
                encoder,
                decoder,
                joiner,
            } => {
                mc.transducer.encoder = Some(p(encoder)?);
                mc.transducer.decoder = Some(p(decoder)?);
                mc.transducer.joiner = Some(p(joiner)?);
                mc.model_type = Some("nemo_transducer".into());
                cfg.decoding_method = Some("greedy_search".into());
                // Measured: Parakeet TDT drops utterances in chunks that
                // span a speaker change (crates/dictate-bench/eval).
                (60.0, false, true, true)
            }
            ModelFiles::Whisper { encoder, decoder } => {
                mc.whisper.encoder = Some(p(encoder)?);
                mc.whisper.decoder = Some(p(decoder)?);
                mc.whisper.language = language.map(String::from);
                mc.whisper.task = Some("transcribe".into());
                mc.whisper.tail_paddings = -1;
                mc.whisper.enable_token_timestamps = true;
                (28.0, false, true, false)
            }
            ModelFiles::NemoCtc { model } => {
                mc.nemo_ctc.model = Some(p(model)?);
                (60.0, false, true, false)
            }
        };
        let recognizer = sherpa_onnx::OfflineRecognizer::create(&cfg).ok_or_else(|| {
            DictateError::Model("failed to load ASR model (corrupt or incompatible)".into())
        })?;
        Ok(Self {
            id: id.into(),
            recognizer,
            max_chunk_s,
            supports_hotwords,
            timestamps,
            single_speaker,
        })
    }
}

impl AsrEngine for SherpaAsr {
    fn id(&self) -> &str {
        &self.id
    }

    fn max_chunk_secs(&self) -> f32 {
        self.max_chunk_s
    }
    fn has_word_timestamps(&self) -> bool {
        self.timestamps
    }
    fn prefers_single_speaker_chunks(&self) -> bool {
        self.single_speaker
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        offset_ms: u64,
        opts: &DecodeOptions,
    ) -> Result<Vec<Word>> {
        if pcm.iter().any(|s| !s.is_finite()) {
            return Err(DictateError::Inference("non-finite audio samples".into()));
        }
        let stream = if self.supports_hotwords && !opts.hotwords.is_empty() {
            self.recognizer
                .create_stream_with_hotwords(&opts.hotwords.join("/"))
        } else {
            self.recognizer.create_stream()
        };
        stream.accept_waveform(16_000, pcm);
        self.recognizer.decode(&stream);
        let r = stream
            .get_result()
            .ok_or_else(|| DictateError::Inference("no recognition result".into()))?;
        let dur = pcm.len() as f32 / 16_000.0;
        Ok(tokens_to_words(
            &r.tokens,
            r.timestamps.as_deref(),
            dur,
            offset_ms,
            &r.text,
        ))
    }
}
