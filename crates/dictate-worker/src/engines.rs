//! Build inference engines from installed models.
//!
//! Each installed model lives in `models/<id>/` with a `model.json` (its
//! manifest entry) written by the installer after hash verification.

use crate::models::{ModelEntry, Role};
use crate::paths::AppPaths;
use dictate_asr::AsrEngine;
use dictate_core::{DictateError, Result, Tier};
use dictate_diar::vad::{EnergyVad, Vad};
use dictate_diar::{Denoiser, Diarizer, VoiceExtractor};
use dictate_llm::LlmEngine;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Engines {
    pub vad: Box<dyn Vad>,
    pub asr: Box<dyn AsrEngine>,
    /// A second recogniser for chunks the first returns almost nothing for
    /// (see `dictate_asr::longform::transcribe_long_with`).
    pub fallback_asr: Option<Box<dyn AsrEngine>>,
    pub diarizer: Option<Box<dyn Diarizer>>,
    /// Separates overlapping speakers so each can be transcribed.
    pub extractor: Option<Box<dyn VoiceExtractor>>,
    /// Cleans the listening copy (never the audio the transcriber hears).
    pub denoiser: Option<Box<dyn Denoiser>>,
    pub llm: Option<Box<dyn LlmEngine>>,
    /// Human-readable description of what was loaded (for the UI / logs).
    pub summary: Vec<String>,
    /// The tier whose models were loaded, when they are real ones (not the
    /// demo engine): final-pass speed is recorded against it.
    pub tier: Option<Tier>,
    /// Where transcription runs: "neural_engine" or "cpu".
    pub asr_hardware: &'static str,
    /// Why transcription is on the CPU although a Neural Engine model is
    /// installed (shown in the session: fail visible, not silent).
    pub asr_note: Option<String>,
    /// Set if the Neural Engine failed mid-job and the CPU took over.
    pub ane_failed: Option<Arc<AtomicBool>>,
}

impl Engines {
    /// The engine transcription actually used so far.
    pub fn asr_hardware_now(&self) -> &'static str {
        match &self.ane_failed {
            Some(f) if f.load(Ordering::Relaxed) => "cpu",
            _ => self.asr_hardware,
        }
    }
}

/// Kind of the Core ML Parakeet, run by the `dictate-ane` helper.
pub const COREML_KIND: &str = "coreml_tdt";

/// Whether this build can run Core ML models on the Neural Engine.
pub const NEURAL_ENGINE_PLATFORM: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

/// True when transcription will use the Neural Engine: Apple Silicon, the
/// Core ML model installed, and the helper shipped beside this program.
pub fn neural_engine_ready(paths: &AppPaths) -> bool {
    NEURAL_ENGINE_PLATFORM
        && installed(paths).iter().any(|m| m.entry.kind == COREML_KIND)
        && std::env::current_exe()
            .ok()
            .and_then(|e| dictate_asr::ane::AneAsr::helper_beside(&e))
            .is_some()
}

#[derive(Clone)]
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

/// The installed model for `role`, preferring one made for `tier`. Core ML
/// models are not returned: only the Neural Engine helper runs them.
pub fn by_role(models: &[InstalledModel], role: Role, tier: Tier) -> Option<&InstalledModel> {
    let usable = |m: &&InstalledModel| m.entry.role == role && m.entry.kind != COREML_KIND;
    models
        .iter()
        .filter(usable)
        .find(|m| m.entry.tiers.contains(&tier))
        .or_else(|| models.iter().find(usable))
}

/// Load engines for the final pass. In demo mode (no models), a scripted ASR
/// and energy VAD are used so the UI can be exercised end-to-end.
///
/// `low_power`: the notes model is the tier-A one where installed, with half
/// the threads (the low-power profile of the power policy).
pub fn load(
    paths: &AppPaths,
    tier: Tier,
    threads: usize,
    demo_mode: bool,
    low_power: bool,
) -> Result<Engines> {
    let models = installed(paths);
    let mut summary = Vec::new();
    let _ = (&models, threads);
    let (llm_tier, llm_threads) = if low_power {
        (Tier::A, (threads / 2).max(1))
    } else {
        (tier, threads)
    };

    #[cfg(feature = "sherpa")]
    {
        if let Some(mut e) = sherpa_engines(&models, tier, threads as i32, &mut summary)? {
            e.llm = load_llm(&models, llm_tier, llm_threads, &mut e.summary);
            e.tier = Some(tier);
            return Ok(e);
        }
    }

    if demo_mode {
        summary.push("demo: scripted ASR, energy VAD, extractive notes".into());
        let llm = load_llm(&models, llm_tier, llm_threads, &mut summary);
        return Ok(Engines {
            vad: Box::new(EnergyVad::default()),
            asr: Box::new(dictate_asr::mock::ScriptedEngine::words_per_second(2.2)),
            fallback_asr: None,
            diarizer: None,
            extractor: None,
            denoiser: None,
            llm,
            summary,
            tier: None,
            asr_hardware: "cpu",
            asr_note: None,
            ane_failed: None,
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
    let (asr, asr_hardware, asr_note, ane_failed) =
        neural_engine_asr(models, tier, asr_m, threads, summary)?;
    // Parakeet drops speech under babble and crosstalk where Moonshine
    // keeps it (docs/BENCHMARKS.md), so an installed Moonshine model backs
    // it up on sparse chunks.
    let fallback_asr: Option<Box<dyn AsrEngine>> = if asr.prefers_single_speaker_chunks() {
        let candidates = || {
            models.iter().filter(|m| {
                // Any other final-pass model; one installed before
                // `fallback_tiers` existed has no such field.
                m.entry.role == Role::FinalAsr
                    && m.entry.id != asr_m.entry.id
                    && m.entry.kind != COREML_KIND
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
    let denoiser: Option<Box<dyn Denoiser>> = match by_role(models, Role::Denoiser, tier)
        .filter(|m| m.entry.kind == "gtcrn")
        .and_then(|m| Some((m, m.file("gtcrn")?)))
    {
        Some((m, model)) => {
            summary.push(format!("listening clean-up: {}", m.entry.id));
            Some(Box::new(dictate_diar::sherpa::SherpaDenoiser::new(
                dictate_diar::sherpa::DenoiserModel::Gtcrn(&model),
                1,
            )?))
        }
        None => None,
    };
    Ok(Some(Engines {
        vad,
        asr,
        fallback_asr,
        diarizer,
        extractor,
        denoiser,
        llm: None,
        summary: std::mem::take(summary),
        tier: None,
        asr_hardware,
        asr_note,
        ane_failed,
    }))
}

#[cfg(feature = "sherpa")]
type AsrChoice = (
    Box<dyn AsrEngine>,
    &'static str,
    Option<String>,
    Option<Arc<AtomicBool>>,
);

/// The final-pass recogniser: the Core ML Parakeet on the Neural Engine
/// when this is Apple Silicon, it is installed and its helper starts, with
/// the ONNX model (`onnx`) built only if the helper fails; else `onnx` on
/// the CPU.
#[cfg(feature = "sherpa")]
fn neural_engine_asr(
    models: &[InstalledModel],
    _tier: Tier,
    onnx: &InstalledModel,
    threads: i32,
    summary: &mut Vec<String>,
) -> Result<AsrChoice> {
    use dictate_asr::ane::{AneAsr, FailoverAsr};
    // `DICTATE_ASR_ENGINE=cpu`: the CPU path even where the Neural Engine
    // works, to compare the two (scripts/mac-check.sh).
    let forced_cpu = std::env::var("DICTATE_ASR_ENGINE").as_deref() == Ok("cpu");
    let coreml = models
        .iter()
        .find(|m| m.entry.kind == COREML_KIND)
        .filter(|_| !forced_cpu);
    let mut note = None;
    if let (true, Some(cm)) = (NEURAL_ENGINE_PLATFORM, coreml) {
        let helper = std::env::current_exe()
            .ok()
            .and_then(|e| AneAsr::helper_beside(&e));
        match helper.map(|h| AneAsr::spawn(&h, &cm.dir)) {
            Some(Ok(ane)) => {
                summary.push(format!(
                    "asr: {} (Neural Engine, {}); CPU fallback: {}",
                    cm.entry.id,
                    ane.compute_units(),
                    onnx.entry.id
                ));
                let fb = onnx.clone();
                let f = FailoverAsr::new(
                    Box::new(ane),
                    Box::new(move || {
                        Ok(Box::new(build_sherpa_asr(&fb, threads)?) as Box<dyn AsrEngine>)
                    }),
                );
                let failed = f.failed_flag();
                return Ok((Box::new(f), "neural_engine", None, Some(failed)));
            }
            Some(Err(e)) => {
                tracing::warn!(code = %e.code(), error = %e, "Neural Engine helper did not start");
                note =
                    Some("Transcribed on the CPU: the Neural Engine was not available".to_string());
            }
            None => {
                tracing::warn!("Neural Engine helper not found beside the worker");
                note =
                    Some("Transcribed on the CPU: the Neural Engine helper is missing".to_string());
            }
        }
    }
    let asr = build_sherpa_asr(onnx, threads)?;
    summary.push(format!("asr: {} (CPU)", onnx.entry.id));
    Ok((Box::new(asr), "cpu", note, None))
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
                platforms: vec![],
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
