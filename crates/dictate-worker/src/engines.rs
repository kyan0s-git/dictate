//! Build inference engines from installed models.
//!
//! Each installed model lives in `models/<id>/` with a `model.json` (its
//! manifest entry) written by the installer after hash verification.

use crate::models::{ModelEntry, Role};
use crate::paths::AppPaths;
use dictate_asr::AsrEngine;
use dictate_core::{DictateError, Result, Tier};
use dictate_diar::vad::{EnergyVad, Vad};
use dictate_diar::Diarizer;
use dictate_llm::LlmEngine;
use std::path::PathBuf;

pub struct Engines {
    pub vad: Box<dyn Vad>,
    pub asr: Box<dyn AsrEngine>,
    pub diarizer: Option<Box<dyn Diarizer>>,
    pub llm: Option<Box<dyn LlmEngine>>,
    /// Human-readable description of what was loaded (for the UI / logs).
    pub summary: Vec<String>,
}

pub struct InstalledModel {
    pub entry: ModelEntry,
    pub dir: PathBuf,
}

impl InstalledModel {
    /// First file whose name contains `needle` (case-insensitive).
    pub fn file(&self, needle: &str) -> Option<PathBuf> {
        let n = needle.to_lowercase();
        self.entry
            .files
            .iter()
            .map(|f| f.path.as_str())
            .find(|p| {
                p.to_lowercase()
                    .rsplit('/')
                    .next()
                    .is_some_and(|base| base.contains(&n))
            })
            .map(|p| self.dir.join(p))
    }
}

pub fn installed(paths: &AppPaths) -> Vec<InstalledModel> {
    let Ok(rd) = std::fs::read_dir(paths.models_dir()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(json) = std::fs::read_to_string(dir.join("model.json")) else {
            continue;
        };
        match serde_json::from_str::<ModelEntry>(&json) {
            Ok(entry) => out.push(InstalledModel { entry, dir }),
            Err(e) => tracing::warn!(error = %e, "ignoring unreadable model.json"),
        }
    }
    out.sort_by(|a, b| a.entry.id.cmp(&b.entry.id));
    out
}

pub fn by_role<'a>(
    models: &'a [InstalledModel],
    role: Role,
    tier: Tier,
) -> Option<&'a InstalledModel> {
    models
        .iter()
        .filter(|m| m.entry.role == role)
        .find(|m| m.entry.tiers.contains(&tier))
        .or_else(|| models.iter().find(|m| m.entry.role == role))
}

/// Load engines for the final pass. In demo mode (no models), a scripted ASR
/// and energy VAD are used so the UI can be exercised end-to-end.
pub fn load(paths: &AppPaths, tier: Tier, threads: usize, demo_mode: bool) -> Result<Engines> {
    let models = installed(paths);
    let mut summary = Vec::new();
    let _ = (&models, threads);

    #[cfg(feature = "sherpa")]
    {
        if let Some(mut e) = sherpa_engines(&models, tier, threads as i32, &mut summary)? {
            e.llm = load_llm(&models, tier, threads, &mut e.summary);
            return Ok(e);
        }
    }

    if demo_mode {
        summary.push("demo: scripted ASR, energy VAD, extractive notes".into());
        let llm = load_llm(&models, tier, threads, &mut summary);
        return Ok(Engines {
            vad: Box::new(EnergyVad::default()),
            asr: Box::new(dictate_asr::mock::ScriptedEngine::words_per_second(2.2)),
            diarizer: None,
            llm,
            summary,
        });
    }
    Err(DictateError::Model(
        "no speech recognition model is installed".into(),
    ))
}

#[allow(unused_variables)]
fn load_llm(
    models: &[InstalledModel],
    tier: Tier,
    threads: usize,
    summary: &mut Vec<String>,
) -> Option<Box<dyn LlmEngine>> {
    #[cfg(feature = "llama")]
    {
        let m = by_role(models, Role::Llm, tier)?;
        let gguf = m.file(".gguf")?;
        let ctx = if tier == Tier::A { 4096 } else { 8192 };
        match dictate_llm::llama::LlamaEngine::load(
            m.entry.id.clone(),
            &gguf,
            ctx,
            threads as i32,
            0,
        ) {
            Ok(e) => {
                summary.push(format!("llm: {}", m.entry.id));
                return Some(Box::new(e));
            }
            Err(e) => {
                tracing::warn!(code = %e.code(), "LLM failed to load; using extractive notes")
            }
        }
    }
    summary.push("notes: extractive".into());
    None
}

#[cfg(feature = "sherpa")]
fn build_sherpa_asr(
    asr_m: &InstalledModel,
    threads: i32,
) -> Result<dictate_asr::sherpa::SherpaAsr> {
    use dictate_asr::sherpa::{ModelFiles, SherpaAsr};
    let need = |m: &InstalledModel, n: &str| {
        m.file(n)
            .ok_or_else(|| DictateError::Model(format!("{}: missing {n}", m.entry.id)))
    };
    let tokens = need(asr_m, "tokens")?;
    let files = match asr_m.entry.kind.as_str() {
        "moonshine" => ModelFiles::Moonshine {
            preprocessor: asr_m.file("preprocess"),
            encoder: need(asr_m, "encode")?,
            uncached_decoder: asr_m.file("uncached"),
            cached_decoder: asr_m
                .file("cached_decode")
                .filter(|p| !p.to_string_lossy().contains("uncached")),
            merged_decoder: asr_m.file("merged"),
        },
        "nemo_transducer" => ModelFiles::NemoTransducer {
            encoder: need(asr_m, "encoder")?,
            decoder: need(asr_m, "decoder")?,
            joiner: need(asr_m, "joiner")?,
        },
        "whisper" => ModelFiles::Whisper {
            encoder: need(asr_m, "encoder")?,
            decoder: need(asr_m, "decoder")?,
        },
        "nemo_ctc" => ModelFiles::NemoCtc {
            model: need(asr_m, ".onnx")?,
        },
        other => return Err(DictateError::Model(format!("unsupported ASR kind {other}"))),
    };
    SherpaAsr::new(
        asr_m.entry.id.clone(),
        &files,
        &tokens,
        threads,
        "cpu",
        None,
    )
}

/// ASR for live captions: the live-role model (small and fast), else the
/// final one; a scripted engine in demo mode.
pub fn load_live_asr(
    paths: &AppPaths,
    tier: Tier,
    threads: usize,
    demo_mode: bool,
) -> Result<Box<dyn AsrEngine>> {
    let models = installed(paths);
    #[cfg(feature = "sherpa")]
    {
        if let Some(m) =
            by_role(&models, Role::LiveAsr, tier).or_else(|| by_role(&models, Role::FinalAsr, tier))
        {
            return Ok(Box::new(build_sherpa_asr(m, threads as i32)?));
        }
    }
    let _ = (&models, tier, threads);
    if demo_mode {
        return Ok(Box::new(
            dictate_asr::mock::ScriptedEngine::words_per_second(2.2),
        ));
    }
    Err(DictateError::Model(
        "no live speech recognition model is installed".into(),
    ))
}

#[cfg(feature = "sherpa")]
fn sherpa_engines(
    models: &[InstalledModel],
    tier: Tier,
    threads: i32,
    summary: &mut Vec<String>,
) -> Result<Option<Engines>> {
    use dictate_diar::sherpa::{PyannoteDiarizer, SileroVad};

    let Some(asr_m) =
        by_role(models, Role::FinalAsr, tier).or_else(|| by_role(models, Role::LiveAsr, tier))
    else {
        return Ok(None);
    };
    let asr = build_sherpa_asr(asr_m, threads)?;
    summary.push(format!("asr: {}", asr_m.entry.id));

    let vad: Box<dyn Vad> = match by_role(models, Role::Vad, tier).and_then(|m| m.file(".onnx")) {
        Some(p) => {
            summary.push("vad: silero".into());
            Box::new(SileroVad::new(&p, 1)?)
        }
        None => {
            summary.push("vad: energy (fallback)".into());
            Box::new(EnergyVad::default())
        }
    };
    let diarizer: Option<Box<dyn Diarizer>> = match (
        by_role(models, Role::Segmentation, tier).and_then(|m| m.file(".onnx")),
        by_role(models, Role::Embedding, tier).and_then(|m| m.file(".onnx")),
    ) {
        (Some(seg), Some(emb)) => {
            summary.push("diarization: pyannote segmentation + embeddings".into());
            Some(Box::new(PyannoteDiarizer::new(&seg, &emb, threads)?))
        }
        _ => {
            summary.push("diarization: unavailable (single speaker)".into());
            None
        }
    };
    Ok(Some(Engines {
        vad,
        asr: Box::new(asr),
        diarizer,
        llm: None,
        summary: std::mem::take(summary),
    }))
}
