//! Build inference engines from installed models.
//!
//! Each installed model lives in `models/<id>/` with a `model.json` (its
//! manifest entry) written by the installer after hash verification.

use crate::models::{ModelEntry, Role};
use crate::paths::AppPaths;
use dictate_asr::AsrEngine;
use dictate_core::{DictateError, Result, Tier};
use dictate_diar::vad::{EnergyVad, Vad};
use dictate_diar::{Diarizer, VoiceExtractor};
use dictate_llm::LlmEngine;
use std::path::PathBuf;

pub struct Engines {
    pub vad: Box<dyn Vad>,
    pub asr: Box<dyn AsrEngine>,
    /// A second recogniser for chunks the first returns almost nothing for
    /// (see `dictate_asr::longform::transcribe_long_with`).
    pub fallback_asr: Option<Box<dyn AsrEngine>>,
    pub diarizer: Option<Box<dyn Diarizer>>,
    /// Separates overlapping speakers so each can be transcribed.
    pub extractor: Option<Box<dyn VoiceExtractor>>,
    pub llm: Option<Box<dyn LlmEngine>>,
    /// Human-readable description of what was loaded (for the UI / logs).
    pub summary: Vec<String>,
    /// The tier whose models were loaded, when they are real ones (not the
    /// demo engine): final-pass speed is recorded against it.
    pub tier: Option<Tier>,
}

pub struct InstalledModel {
    pub entry: ModelEntry,
    pub dir: PathBuf,
}

impl InstalledModel {
    /// The file whose name starts with `needle` (case-insensitive), else the
    /// first whose name contains it. Prefix matches win so that
    /// `cached_decode` never resolves to `uncached_decode…`.
    pub fn file(&self, needle: &str) -> Option<PathBuf> {
        let n = needle.to_lowercase();
        let base = |p: &str| {
            p.to_lowercase()
                .rsplit('/')
                .next()
                .map(str::to_string)
                .unwrap_or_default()
        };
        let paths: Vec<&str> = self.entry.files.iter().map(|f| f.path.as_str()).collect();
        paths
            .iter()
            .find(|p| base(p).starts_with(&n))
            .or_else(|| paths.iter().find(|p| base(p).contains(&n)))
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

pub fn by_role(models: &[InstalledModel], role: Role, tier: Tier) -> Option<&InstalledModel> {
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
            e.tier = Some(tier);
            return Ok(e);
        }
    }

    if demo_mode {
        summary.push("demo: scripted ASR, energy VAD, extractive notes".into());
        let llm = load_llm(&models, tier, threads, &mut summary);
        return Ok(Engines {
            vad: Box::new(EnergyVad::default()),
            asr: Box::new(dictate_asr::mock::ScriptedEngine::words_per_second(2.2)),
            fallback_asr: None,
            diarizer: None,
            extractor: None,
            llm,
            summary,
            tier: None,
        });
    }
    Err(DictateError::Model(
        "no speech recognition model is installed".into(),
    ))
}

/// Layers to offload to the GPU: all of them on Apple Silicon, where the
/// LLM host is built with Metal; none elsewhere (CPU-only builds).
const GPU_LAYERS: u32 = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    999
} else {
    0
};

/// The LLM runs out of process in `dictate-llm-host`, shipped next to the
/// worker (see `dictate_llm::host` for why it cannot share this process).
fn load_llm(
    models: &[InstalledModel],
    tier: Tier,
    threads: usize,
    summary: &mut Vec<String>,
) -> Option<Box<dyn LlmEngine>> {
    let loaded = (|| {
        let m = by_role(models, Role::Llm, tier)?;
        let gguf = m.file(".gguf")?;
        let exe = std::env::current_exe().ok()?;
        let Some(host) = dictate_llm::host::SubprocessLlm::host_beside(&exe) else {
            tracing::warn!("LLM host binary not found; using extractive notes");
            return None;
        };
        let ctx = if tier == Tier::A { 4096 } else { 8192 };
        match dictate_llm::host::SubprocessLlm::spawn(
            &host,
            m.entry.id.clone(),
            &gguf,
            ctx,
            threads as i32,
            GPU_LAYERS,
        ) {
            Ok(e) => Some((m.entry.id.clone(), e)),
            Err(e) => {
                tracing::warn!(code = %e.code(), "LLM failed to load; using extractive notes");
                None
            }
        }
    })();
    match loaded {
        Some((id, e)) => {
            summary.push(format!("llm: {id} (separate process)"));
            Some(Box::new(e))
        }
        None => {
            summary.push("notes: extractive".into());
            None
        }
    }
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
            cached_decoder: asr_m.file("cached_decode"),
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
    // Parakeet drops speech under babble and crosstalk where Moonshine
    // keeps it (docs/BENCHMARKS.md), so an installed Moonshine model backs
    // it up on sparse chunks.
    let fallback_asr: Option<Box<dyn AsrEngine>> = if asr.prefers_single_speaker_chunks() {
        let candidates = || {
            models.iter().filter(|m| {
                // Any other final-pass model; one installed before
                // `fallback_tiers` existed has no such field.
                m.entry.role == Role::FinalAsr && m.entry.id != asr_m.entry.id
            })
        };
        match candidates()
            .find(|m| m.entry.fallback_tiers.contains(&tier))
            .or_else(|| candidates().next())
        {
            Some(m) => {
                summary.push(format!("fallback asr: {}", m.entry.id));
                Some(Box::new(build_sherpa_asr(m, threads)?))
            }
            None => None,
        }
    } else {
        None
    };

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
    // Prefer an embedding model tuned for second-stage clustering.
    let emb_m = models
        .iter()
        .find(|m| m.entry.role == Role::Embedding && m.entry.cluster_threshold.is_some())
        .or_else(|| by_role(models, Role::Embedding, tier));
    let diarizer: Option<Box<dyn Diarizer>> = match (
        by_role(models, Role::Segmentation, tier).and_then(|m| m.file(".onnx")),
        emb_m.and_then(|m| m.file(".onnx").map(|f| (f, m))),
    ) {
        (Some(seg), Some((emb, m))) => {
            summary.push(format!(
                "diarization: pyannote segmentation + {}{}",
                m.entry.id,
                if m.entry.cluster_threshold.is_some() {
                    " (re-clustered)"
                } else {
                    ""
                }
            ));
            Some(Box::new(PyannoteDiarizer::new(
                &seg,
                &emb,
                threads,
                m.entry.cluster_threshold,
            )?))
        }
        _ => {
            summary.push("diarization: unavailable (single speaker)".into());
            None
        }
    };
    let extractor: Option<Box<dyn VoiceExtractor>> =
        match by_role(models, Role::VoiceExtractor, tier)
            .and_then(|m| Some((m, m.file("enroll")?, m.file("chunk")?)))
        {
            Some((m, enroll, chunk)) if diarizer.is_some() => {
                summary.push(format!("overlapped speech: {}", m.entry.id));
                Some(Box::new(dictate_diar::sherpa::SherpaVoiceExtractor::new(
                    &enroll, &chunk, threads,
                )?))
            }
            _ => None,
        };
    Ok(Some(Engines {
        vad,
        asr: Box::new(asr),
        fallback_asr,
        diarizer,
        extractor,
        llm: None,
        summary: std::mem::take(summary),
        tier: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelFile;

    #[test]
    fn file_lookup_prefers_prefix() {
        let f = |p: &str| ModelFile {
            path: p.into(),
            url: String::new(),
            sha256: String::new(),
            size: 1,
            member: None,
        };
        let m = InstalledModel {
            entry: ModelEntry {
                id: "m".into(),
                version: "1".into(),
                role: Role::LiveAsr,
                kind: "moonshine".into(),
                license: "MIT".into(),
                attribution: None,
                cluster_threshold: None,
                archive: None,
                tiers: vec![],
                fallback_tiers: vec![],
                languages: vec![],
                files: vec![
                    f("uncached_decode.int8.onnx"),
                    f("cached_decode.int8.onnx"),
                    f("encode.int8.onnx"),
                    f("Qwen3.gguf"),
                ],
            },
            dir: PathBuf::from("/m"),
        };
        assert_eq!(
            m.file("cached_decode"),
            Some(PathBuf::from("/m/cached_decode.int8.onnx"))
        );
        assert_eq!(
            m.file("uncached"),
            Some(PathBuf::from("/m/uncached_decode.int8.onnx"))
        );
        assert_eq!(m.file("encode"), Some(PathBuf::from("/m/encode.int8.onnx")));
        assert_eq!(m.file(".gguf"), Some(PathBuf::from("/m/Qwen3.gguf")));
        assert_eq!(m.file("joiner"), None);
    }
}
