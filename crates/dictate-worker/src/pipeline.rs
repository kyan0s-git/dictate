//! Resumable finalisation pipeline (SPEC §3.3, §5, §6, §8).
//!
//! Stages run in order; each writes its result + status to the `job` table in
//! one transaction, so re-running after a crash skips completed stages and
//! the ASR stage resumes from its last finished chunk.

use crate::engines::Engines;
use crate::paths::{exists, AppPaths};
use dictate_align::{
    assign_speakers, build_segments, unweave_overlaps, SegmentationOptions, SpeakerTurn,
};
use dictate_asr::longform::{transcribe_long_with, Barrier, LongformOptions};
use dictate_asr::vocab::Vocabulary;
use dictate_asr::DecodeOptions;
use dictate_audio::opus_store::{
    decode_ogg_opus, encode_ogg_opus, open_file_bytes, seal_file_bytes, OpusQuality,
};
use dictate_audio::{dsp, spool};
use dictate_core::transcript::TranscriptDoc;
use dictate_core::{
    DictateError, Result, SessionId, SessionState, SpeakerId, Tier, TranscriptKind, Transition,
    Word,
};
use dictate_crypto::Key;
use dictate_diar::channel::{spans_to_turns, suppress_bleed, YOU};
use dictate_diar::DiarizeOptions;
use dictate_llm::notes::NotesInput;
use dictate_llm::{extractive, NoteDoc, Template};
use dictate_store::{JobStatus, NoteItemRow, Store};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

/// Diarization runs first so ASR chunks can be cut at speaker changes.
pub const STAGES: &[&str] = &["diarize", "asr", "align", "notes", "transcode"];

pub trait ProgressSink {
    fn progress(&mut self, stage: &str, done: usize, total: usize);
    fn stage_done(&mut self, stage: &str, skipped: bool, note: Option<String>);
    /// Asked before each stage that still has to run. `false` stops the
    /// job here (the power policy wants it to wait, or to restart the worker
    /// with another profile); finished stages stay checkpointed.
    fn may_continue(&mut self, _next_stage: &str) -> bool {
        true
    }
}

pub struct NullSink;
impl ProgressSink for NullSink {
    fn progress(&mut self, _: &str, _: usize, _: usize) {}
    fn stage_done(&mut self, _: &str, _: bool, _: Option<String>) {}
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AsrCheckpoint {
    /// Channel currently being transcribed.
    channel: usize,
    next_chunk: usize,
    /// Finished words per channel.
    words: Vec<Vec<Word>>,
    gaps: Vec<(u64, u64)>,
    done: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DiarCheckpoint {
    turns: Vec<SpeakerTurn>,
    /// Mic-channel own-speech ranges (ms) in channel-aware mode.
    own_ms: Vec<(u64, u64)>,
}

fn enc<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    postcard::to_allocvec(v).map_err(|e| DictateError::Internal(e.to_string()))
}

fn dec<T: for<'de> Deserialize<'de>>(b: &[u8]) -> Result<T> {
    postcard::from_bytes(b).map_err(|e| DictateError::Storage(format!("checkpoint: {e}")))
}

/// Load the session's audio as f32 channels at 16 kHz: from the spool if it
/// still exists (lossless), otherwise from warm Opus storage (re-run).
pub fn load_audio(paths: &AppPaths, key: &Key, id: SessionId) -> Result<Vec<Vec<f32>>> {
    let sp = paths.spool(id);
    if exists(&sp) {
        let report = spool::recover(&sp, key)?;
        if !report.quarantined.is_empty() {
            tracing::warn!(
                n = report.quarantined.len(),
                "spool had damaged chunks; gaps inserted"
            );
        }
        let (_, chans) = spool::read_timeline(&sp, key)?;
        return Ok(chans.iter().map(|c| dsp::i16_to_f32(c)).collect());
    }
    let mut chans = Vec::new();
    for c in 0..8 {
        let p = paths.opus(id, c);
        if !exists(&p) {
            break;
        }
        let sealed = std::fs::read(&p)?;
        let ogg = open_file_bytes(key, &sealed, id.to_string().as_bytes())?;
        chans.push(dsp::i16_to_f32(&decode_ogg_opus(&ogg)?));
    }
    if chans.is_empty() {
        return Err(DictateError::NotFound("session audio".into()));
    }
    Ok(chans)
}

/// Hesitations dropped by the "remove filler words" setting. Words that
/// carry meaning ("mhm" for yes, "like", "you know") are kept.
const FILLERS: &[&str] = &["um", "umm", "uh", "uhh", "uhm", "erm", "er", "hmm", "ah"];

/// Drop filler words. Punctuation they carried moves to the word before,
/// and a capital they had moves to the word after, so sentences stay intact.
pub fn remove_fillers(words: &mut Vec<Word>) {
    let mut out: Vec<Word> = Vec::with_capacity(words.len());
    let mut capitalise_next = false;
    for mut w in std::mem::take(words) {
        let core: String = w
            .text
            .chars()
            .filter(|c| c.is_alphabetic())
            .flat_map(char::to_lowercase)
            .collect();
        if FILLERS.contains(&core.as_str()) {
            let end: String = w
                .text
                .chars()
                .rev()
                .take_while(|c| matches!(c, '.' | '?' | '!'))
                .collect();
            if let Some(prev) = out.last_mut() {
                // "safe, um." → "safe."; "the, uh, reactor" → "the reactor".
                if !end.is_empty() || (w.text.ends_with(',') && prev.text.ends_with(',')) {
                    let trimmed = prev.text.trim_end_matches([',', ';', ':']).to_string();
                    prev.text = trimmed + &end;
                }
            }
            capitalise_next |= w.text.starts_with(char::is_uppercase) || !end.is_empty();
            continue;
        }
        if capitalise_next {
            let mut c = w.text.chars();
            if let Some(f) = c.next() {
                w.text = f.to_uppercase().collect::<String>() + c.as_str();
            }
            capitalise_next = false;
        }
        out.push(w);
    }
    *words = out;
}

/// Average the channels into one track.
pub fn mix_down(chans: &[Vec<f32>]) -> Vec<f32> {
    let len = chans.iter().map(Vec::len).max().unwrap_or(0);
    let n = chans.len().max(1) as f32;
    (0..len)
        .map(|i| {
            chans
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0))
                .sum::<f32>()
                / n
        })
        .collect()
}

/// The cleaned-up copy for listening (the transcriber never hears it).
pub fn listening_copy(
    chans: &[Vec<f32>],
    denoiser: Option<&mut (dyn dictate_diar::Denoiser + 'static)>,
) -> Vec<f32> {
    let mono = mix_down(chans);
    let opts = dictate_audio::enhance::EnhanceOptions::default();
    match denoiser {
        Some(d) => {
            let mut f = |x: &[f32]| match d.denoise(x) {
                Ok(y) => Some(y),
                Err(e) => {
                    tracing::warn!(error = %e, "listening clean-up: denoiser failed, piece kept");
                    None
                }
            };
            dictate_audio::enhance::enhance(&mono, Some(&mut f), &opts)
        }
        None => dictate_audio::enhance::enhance(&mono, None, &opts),
    }
}

/// The cleaned-up listening copy, if one was made.
pub fn load_clean(paths: &AppPaths, key: &Key, id: SessionId) -> Result<Option<Vec<f32>>> {
    let p = paths.clean_opus(id);
    if !exists(&p) {
        return Ok(None);
    }
    let sealed = std::fs::read(&p)?;
    let ogg = open_file_bytes(key, &sealed, id.to_string().as_bytes())?;
    Ok(Some(dsp::i16_to_f32(&decode_ogg_opus(&ogg)?)))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn ms_ranges_to_turns(r: &[(u64, u64)], sp: SpeakerId) -> Vec<SpeakerTurn> {
    r.iter()
        .map(|&(s, e)| SpeakerTurn {
            start_ms: s,
            end_ms: e,
            speaker: sp,
            confidence: 1.0,
        })
        .collect()
}

/// Speaker-change times for one channel's ASR chunking: the middle of the
/// pause between two speakers' turns, or the start of the new turn when they
/// overlap. The mic channel in channel-aware mode is a single speaker.
fn asr_barriers(diar: &DiarCheckpoint, channel: usize, channel_aware: bool) -> Vec<Barrier> {
    if channel_aware && channel == 0 {
        return Vec::new();
    }
    let mut turns: Vec<&SpeakerTurn> = diar
        .turns
        .iter()
        .filter(|t| !channel_aware || t.speaker != YOU)
        .collect();
    turns.sort_by_key(|t| t.start_ms);
    speaker_changes(&turns)
}

/// Speaker changes: the middle of the gap between two turns (hard: the
/// diarizer heard a pause), or the start of an overlapping turn (soft).
fn speaker_changes(turns: &[&SpeakerTurn]) -> Vec<Barrier> {
    turns
        .windows(2)
        .filter(|w| w[0].speaker != w[1].speaker)
        .map(|w| {
            let (end, start) = (w[0].end_ms, w[1].start_ms);
            if start >= end + MIN_HARD_GAP_MS {
                Barrier {
                    ms: end + (start - end) / 2,
                    hard: true,
                }
            } else {
                Barrier {
                    ms: start.min(end),
                    hard: false,
                }
            }
        })
        .collect()
}

/// A shorter gap between two diarizer turns is boundary jitter, not a pause.
const MIN_HARD_GAP_MS: u64 = 100;

/// Store this machine's final-pass speed for `tier` (an average over jobs)
/// so the app can check the tier against the budget. Short recordings are
/// skipped: fixed start-up costs dominate them.
fn record_final_pass(store: &Store, tier: Tier, took: std::time::Duration, duration_ms: i64) {
    if duration_ms < 60_000 {
        return;
    }
    let rtf = took.as_secs_f32() * 1000.0 / duration_ms as f32;
    let key = dictate_core::hardware::final_rtf_setting(tier);
    let old = store
        .setting(&key)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<f32>().ok());
    let new = dictate_core::hardware::record_final_rtf(old, rtf);
    if let Err(e) = store.set_setting(&key, &format!("{new:.4}")) {
        tracing::warn!(code = %e.code(), "could not record final-pass speed");
    }
}

fn job_done(store: &Store, id: SessionId, stage: &str) -> Result<Option<Option<Vec<u8>>>> {
    Ok(store
        .jobs(id)?
        .into_iter()
        .find(|j| j.stage == stage && matches!(j.status, JobStatus::Done | JobStatus::Skipped))
        .map(|j| j.checkpoint))
}

/// Run (or resume) finalisation for one session. `Ok(false)`: the sink
/// asked to stop between stages; the session stays in Finalizing and the
/// next call resumes at the first unfinished stage.
pub fn finalize(
    store: &mut Store,
    paths: &AppPaths,
    engines: &mut Engines,
    id: SessionId,
    sink: &mut dyn ProgressSink,
) -> Result<bool> {
    let session = store.session(id)?;
    match session.state {
        SessionState::Recovering => {
            store.transition(id, Transition::RecoveryComplete, serde_json::json!({}))?;
        }
        SessionState::NeedsAttention => {
            store.transition(id, Transition::Retry, serde_json::json!({}))?;
        }
        SessionState::Ready => {
            store.transition(id, Transition::Rerun, serde_json::json!({}))?;
        }
        SessionState::Waiting => {
            store.transition(id, Transition::Proceed, serde_json::json!({}))?;
        }
        SessionState::Finalizing => {}
        other => {
            return Err(DictateError::Internal(format!(
                "cannot finalise a session in state {}",
                other.as_str()
            )))
        }
    }
    match run_stages(store, paths, engines, id, sink) {
        Ok(false) => Ok(false),
        Ok(true) => {
            store.transition(id, Transition::JobsSucceeded, serde_json::json!({}))?;
            Ok(true)
        }
        Err(e) => {
            tracing::error!(code = %e.code(), "finalisation failed");
            let _ = store.transition(
                id,
                Transition::JobsFailed,
                serde_json::json!({ "code": e.code().to_string() }),
            );
            Err(e)
        }
    }
}

fn run_stages(
    store: &mut Store,
    paths: &AppPaths,
    engines: &mut Engines,
    id: SessionId,
    sink: &mut dyn ProgressSink,
) -> Result<bool> {
    // Stop before `stage` if it still has to run and the sink says so.
    let stop_before = |store: &Store, sink: &mut dyn ProgressSink, stage: &str| -> Result<bool> {
        Ok(job_done(store, id, stage)?.is_none() && !sink.may_continue(stage))
    };
    if stop_before(store, sink, "diarize")? {
        return Ok(false);
    }
    let key = store.session_key(id)?;
    let mut audio = load_audio(paths, &key, id)?;
    // Quiet recordings (a far-away speaker, a low input gain) are brought
    // up before VAD, diarization and ASR; the stored audio is unchanged.
    let gain = {
        let refs: Vec<&[f32]> = audio.iter().map(Vec::as_slice).collect();
        dsp::speech_gain(&refs)
    };
    if gain > 1.0 {
        tracing::info!(
            gain_db = 20.0 * gain.log10(),
            "quiet recording; raising its level"
        );
        for ch in &mut audio {
            dsp::apply_gain(ch, gain);
        }
    }
    let duration_ms = audio.first().map_or(0, |c| c.len() as i64 * 1000 / 16_000);
    store.update_session_meta(id, None, None, Some(duration_ms))?;
    let channel_aware = audio.len() == 2;
    let session = store.session(id)?;
    let vocab_terms: Vec<String> = store
        .setting(&format!("vocab:{}", session.workspace_id))?
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let decode = DecodeOptions {
        language: session.language.clone(),
        hotwords: vocab_terms.clone(),
    };

    // Final-pass time (diarization + ASR), recorded only when both stages
    // run start to finish in this call, so resumed jobs do not skew it.
    let mut final_pass = Some(std::time::Duration::ZERO);

    // ---- Diarization ---------------------------------------------------------
    let diar: DiarCheckpoint = match job_done(store, id, "diarize")? {
        Some(Some(cp)) => {
            final_pass = None;
            sink.stage_done("diarize", true, None);
            dec(&cp)?
        }
        _ => {
            let t_diar = Instant::now();
            store.upsert_job(id, "diarize", JobStatus::Running, None, None)?;
            sink.progress("diarize", 0, 1);
            // The user can say how many people speak (session page).
            let num_speakers = store
                .setting(&format!("speakers:{id}"))?
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| (1..=20).contains(n));
            let opts = DiarizeOptions {
                keep_overlaps: engines.extractor.is_some(),
                num_speakers,
                ..Default::default()
            };
            let res = (|| -> Result<DiarCheckpoint> {
                if channel_aware {
                    let mic_spans = engines.vad.detect(&audio[0])?;
                    let own = suppress_bleed(&mic_spans, &audio[0], &audio[1], 480, 1.5);
                    let own_turns = spans_to_turns(&own, YOU, 16_000);
                    let own_ms: Vec<(u64, u64)> =
                        own_turns.iter().map(|t| (t.start_ms, t.end_ms)).collect();
                    let mut turns = own_turns;
                    let remote = match engines.diarizer.as_mut() {
                        Some(d) => d.diarize(&audio[1], &opts)?,
                        None => {
                            let spans = engines.vad.detect(&audio[1])?;
                            spans_to_turns(&spans, SpeakerId(0), 16_000)
                        }
                    };
                    turns.extend(remote.into_iter().map(|t| SpeakerTurn {
                        speaker: SpeakerId(t.speaker.0 + 1),
                        ..t
                    }));
                    Ok(DiarCheckpoint { turns, own_ms })
                } else {
                    let turns = match engines.diarizer.as_mut() {
                        Some(d) => d.diarize(&audio[0], &opts)?,
                        None => ms_ranges_to_turns(&[(0, duration_ms as u64)], SpeakerId(0)),
                    };
                    Ok(DiarCheckpoint {
                        turns,
                        own_ms: vec![],
                    })
                }
            })();
            let cp = match res {
                Ok(c) => c,
                Err(e) => {
                    // Diarization failure is not fatal: fall back to one speaker per channel.
                    tracing::warn!(code = %e.code(), "diarization failed; using single-speaker fallback");
                    let turns = (0..audio.len())
                        .map(|c| SpeakerTurn {
                            start_ms: 0,
                            end_ms: duration_ms as u64,
                            speaker: SpeakerId(c as u32),
                            confidence: 0.0,
                        })
                        .collect();
                    DiarCheckpoint {
                        turns,
                        own_ms: vec![],
                    }
                }
            };
            final_pass = final_pass.map(|d| d + t_diar.elapsed());
            store.upsert_job(id, "diarize", JobStatus::Done, Some(&enc(&cp)?), None)?;
            sink.stage_done("diarize", false, Some(format!("{} turns", cp.turns.len())));
            cp
        }
    };

    // ---- ASR ---------------------------------------------------------------
    let fail = |store: &Store, stage: &str, e: &DictateError| {
        let _ = store.upsert_job(
            id,
            stage,
            JobStatus::Failed,
            None,
            Some(&e.code().to_string()),
        );
    };
    if stop_before(store, sink, "asr")? {
        return Ok(false);
    }
    let asr_cp: AsrCheckpoint = match job_done(store, id, "asr")? {
        Some(Some(cp)) => {
            sink.stage_done("asr", true, None);
            dec(&cp)?
        }
        _ => {
            let prev = store
                .jobs(id)?
                .into_iter()
                .find(|j| j.stage == "asr")
                .and_then(|j| j.checkpoint);
            let mut cp: AsrCheckpoint = prev.as_deref().map(dec).transpose()?.unwrap_or_default();
            if cp.done {
                cp = AsrCheckpoint::default(); // explicit re-run
            }
            if cp.channel > 0 || cp.next_chunk > 0 {
                final_pass = None; // resumed mid-way
            }
            let t_asr = Instant::now();
            cp.words.resize(audio.len(), Vec::new());
            store.upsert_job(id, "asr", JobStatus::Running, None, None)?;
            let res = (|| -> Result<()> {
                for ch in cp.channel..audio.len() {
                    let opts = LongformOptions {
                        resume_from_chunk: if ch == cp.channel { cp.next_chunk } else { 0 },
                        barriers: asr_barriers(&diar, ch, channel_aware),
                        ..Default::default()
                    };
                    let prior = std::mem::take(&mut cp.words[ch]);
                    let mut save_err = None;
                    let r = transcribe_long_with(
                        engines.asr.as_mut(),
                        engines.fallback_asr.as_deref_mut(),
                        engines.vad.as_mut(),
                        &audio[ch],
                        &decode,
                        &opts,
                        prior,
                        |done, total, words| {
                            let snapshot = AsrCheckpoint {
                                channel: ch,
                                next_chunk: done,
                                words: {
                                    let mut w = cp.words.clone();
                                    w[ch] = words.to_vec();
                                    w
                                },
                                gaps: cp.gaps.clone(),
                                done: false,
                            };
                            if let Err(e) = enc(&snapshot).and_then(|b| {
                                store.upsert_job(id, "asr", JobStatus::Running, Some(&b), None)
                            }) {
                                save_err = Some(e);
                            }
                            // Report progress only once the checkpoint is durable.
                            sink.progress("asr", done + ch * total, total * audio.len());
                            Ok(())
                        },
                    )?;
                    if let Some(e) = save_err {
                        return Err(e);
                    }
                    cp.words[ch] = r.words;
                    cp.gaps.extend(r.gaps);
                    cp.channel = ch + 1;
                    cp.next_chunk = 0;
                }
                Ok(())
            })();
            if let Err(e) = res {
                fail(store, "asr", &e);
                return Err(e);
            }
            // Overlapped speech: transcribe each overlapping speaker
            // separately (single-channel recordings; in channel-aware mode
            // the microphone already separates "you").
            if let (false, Some(ex)) = (channel_aware, engines.extractor.as_mut()) {
                let words = std::mem::take(&mut cp.words[0]);
                match crate::overlap::transcribe_overlaps(
                    engines.asr.as_mut(),
                    ex.as_mut(),
                    &audio[0],
                    &diar.turns,
                    words.clone(),
                    &decode,
                ) {
                    Ok((w, st)) => {
                        tracing::info!(
                            regions = st.regions,
                            replaced = st.replaced,
                            words_before = st.words_before,
                            words_after = st.words_after,
                            extracted_ms = st.extracted_ms,
                            "overlap pass"
                        );
                        cp.words[0] = w;
                    }
                    Err(e) => {
                        // Not fatal: keep the main pass's words.
                        tracing::warn!(code = %e.code(), "overlap pass failed");
                        cp.words[0] = words;
                    }
                }
            }
            cp.done = true;
            final_pass = final_pass.map(|d| d + t_asr.elapsed());
            if let (Some(d), Some(tier)) = (final_pass, engines.tier) {
                record_final_pass(store, tier, d, duration_ms);
            }
            store.upsert_job(id, "asr", JobStatus::Done, Some(&enc(&cp)?), None)?;
            sink.stage_done("asr", false, Some(format!("{} gaps", cp.gaps.len())));
            cp
        }
    };

    let ws_kind = store
        .workspaces()?
        .into_iter()
        .find(|w| w.id == session.workspace_id)
        .map(|w| w.kind)
        .unwrap_or_default();
    let template_id = store
        .setting(&format!("template:{id}"))?
        .or(store
            .setting("default_template")?
            .filter(|t| !t.is_empty() && t != "auto"))
        .unwrap_or_else(|| {
            if ws_kind == "course" {
                "lecture".into()
            } else {
                "meeting".into()
            }
        });

    // ---- Alignment → final transcript -----------------------------------------
    if stop_before(store, sink, "align")? {
        return Ok(false);
    }
    let doc: TranscriptDoc = if job_done(store, id, "align")?.is_some() {
        sink.stage_done("align", true, None);
        store
            .latest_transcript(id)?
            .map(|(_, d)| d)
            .ok_or_else(|| DictateError::NotFound("final transcript".into()))?
    } else {
        store.upsert_job(id, "align", JobStatus::Running, None, None)?;
        // Speaker priorities the user chose are kept as they are; the rest
        // is worked out again below.
        let user_roles = store.speaker_roles(id)?.filter(|r| r.user_set);
        if channel_aware {
            store.set_speaker_roles(id, user_roles.as_ref())?;
        }
        let mut words: Vec<Word> = Vec::new();
        if channel_aware {
            let mut mic: Vec<Word> =
                dictate_asr::guards::drop_non_speech(asr_cp.words[0].clone(), &diar.own_ms, 150);
            for w in &mut mic {
                w.speaker = Some(YOU);
            }
            let mut remote = asr_cp.words.get(1).cloned().unwrap_or_default();
            let remote_turns: Vec<SpeakerTurn> = diar
                .turns
                .iter()
                .filter(|t| t.speaker != YOU)
                .copied()
                .collect();
            assign_speakers(&mut remote, &remote_turns);
            for w in &mut remote {
                w.speaker.get_or_insert(SpeakerId(1));
            }
            words.extend(mic);
            words.extend(remote);
        } else {
            words = asr_cp.words.first().cloned().unwrap_or_default();
            let mut turns = diar.turns.clone();
            // Lectures and talks: find the main speaker, told from people
            // near the computer.
            let mut roles = if let Some(r) = user_roles {
                Some((r, Vec::new()))
            } else if template_id != "lecture" {
                None
            } else {
                let emb = engines.diarizer.as_mut().and_then(|d| d.embedder());
                crate::roles::lecture_roles(&turns, &audio[0], emb).unwrap_or_else(|e| {
                    tracing::warn!(code = %e.code(), "finding the main speaker failed");
                    None
                })
            };
            if let Some((r, merge)) = &mut roles {
                if let Some(focus) = r.focus {
                    for t in &mut turns {
                        if merge.contains(&t.speaker.0) {
                            t.speaker = SpeakerId(focus);
                        }
                    }
                }
                // Other people the diarizer left inside the main speaker's turns.
                if let Some(emb) = engines
                    .diarizer
                    .as_mut()
                    .filter(|_| !r.user_set)
                    .and_then(|d| d.embedder())
                {
                    match crate::roles::find_classmates(&mut turns, r, &audio[0], emb) {
                        Ok(n) => tracing::info!(n, "remarks found in the main speaker's turns"),
                        Err(e) => tracing::warn!(code = %e.code(), "remark search failed"),
                    }
                }
            }
            store.set_speaker_roles(id, roles.as_ref().map(|(r, _)| r))?;
            assign_speakers(&mut words, &turns);
        }
        words.sort_by_key(|w| w.start_ms);
        // Confidence from agreement with the live draft (SPEC §5.4).
        if let Some((dictate_core::TranscriptKind::Live, live)) = store.latest_transcript(id)? {
            let live_words: Vec<Word> = live.segments.into_iter().flat_map(|s| s.words).collect();
            dictate_asr::confidence::agreement(&mut words, &live_words);
        }
        if !vocab_terms.is_empty() {
            let n = Vocabulary::new(&vocab_terms).correct(&mut words, 0.6);
            tracing::info!(n, "vocabulary corrections");
        }
        if store.setting("remove_fillers")?.as_deref() == Some("true") {
            remove_fillers(&mut words);
        }
        unweave_overlaps(&mut words);
        let segments = build_segments(words, SegmentationOptions::default());
        let doc = TranscriptDoc {
            language: session.language.clone(),
            model_ids: vec![engines.asr.id().to_string()],
            segments,
            gaps: asr_cp.gaps.clone(),
        };
        store.save_transcript(id, TranscriptKind::Final, &doc)?;
        store.upsert_job(id, "align", JobStatus::Done, None, None)?;
        sink.stage_done(
            "align",
            false,
            Some(format!("{} segments", doc.segments.len())),
        );
        doc
    };

    // ---- Notes -----------------------------------------------------------------
    if stop_before(store, sink, "notes")? {
        return Ok(false);
    }
    if job_done(store, id, "notes")?.is_some() {
        sink.stage_done("notes", true, None);
    } else {
        store.upsert_job(id, "notes", JobStatus::Running, None, None)?;
        let template = Template::builtin(&template_id)
            .or_else(|| Template::builtin("meeting"))
            .ok_or_else(|| DictateError::Internal("templates".into()))?;
        let names: std::collections::HashMap<u32, String> =
            store.speaker_names(id)?.into_iter().collect();
        let speaker_name = |s: Option<u32>| match s {
            Some(x) => names.get(&x).cloned().unwrap_or_else(|| {
                if channel_aware && x == 0 {
                    "You".into()
                } else {
                    format!("Speaker {}", x + 1)
                }
            }),
            None => "Unknown".into(),
        };
        // Speaker priorities: left-out speakers never reach the notes, and
        // with a main speaker the others' side remarks stay out too; their
        // questions, answers and longer contributions stay in.
        let kept_out: Vec<u32> = store
            .speaker_roles(id)?
            .map(|r| r.kept_out(&doc.segments))
            .unwrap_or_default();
        let segments: Vec<_> = doc
            .segments
            .iter()
            .filter(|s| !kept_out.contains(&s.id))
            .cloned()
            .collect();
        if segments.len() < doc.segments.len() {
            tracing::info!(
                left_out = doc.segments.len() - segments.len(),
                "segments left out of the notes by speaker priority"
            );
        }
        let input = NotesInput {
            segments: &segments,
            template: &template,
            speaker_name: &speaker_name,
        };
        let note: NoteDoc = match engines.llm.as_mut() {
            Some(llm) => match dictate_llm::generate_notes(llm.as_mut(), &input, |d, t| {
                sink.progress("notes", d, t)
            }) {
                Ok(n) => n,
                Err(e) => {
                    tracing::warn!(code = %e.code(), "LLM notes failed; falling back to extractive");
                    extractive::notes(&segments, &template, 6)
                }
            },
            None => extractive::notes(&segments, &template, 6),
        };
        let items: Vec<NoteItemRow> = note
            .sections
            .iter()
            .flat_map(|s| {
                s.items.iter().map(|i| NoteItemRow {
                    kind: s.key.clone(),
                    text: i.text.clone(),
                    citations: i.citations.clone(),
                    verified: i.verified,
                })
            })
            .collect();
        let body =
            serde_json::to_value(&note).map_err(|e| DictateError::Internal(e.to_string()))?;
        store.save_note(id, &template.id, &note.generator, &body, &items)?;
        if let Some(t) = &note.title {
            if session.title.trim().is_empty() || session.title.starts_with("Untitled") {
                store.update_session_meta(id, Some(t), None, None)?;
            }
        }
        store.upsert_job(id, "notes", JobStatus::Done, None, None)?;
        sink.stage_done("notes", false, Some(note.generator.clone()));
    }

    // ---- Transcode to warm storage --------------------------------------------
    if exists(&paths.spool(id)) && stop_before(store, sink, "transcode")? {
        return Ok(false);
    }
    if job_done(store, id, "transcode")?.is_some() || !exists(&paths.spool(id)) {
        store.upsert_job(id, "transcode", JobStatus::Done, None, None)?;
        sink.stage_done("transcode", true, None);
    } else {
        store.upsert_job(id, "transcode", JobStatus::Running, None, None)?;
        let quality = match store.setting("opus_quality")?.as_deref() {
            Some("saver" | "compact") => OpusQuality::Saver,
            Some("high") => OpusQuality::High,
            _ => OpusQuality::Standard,
        };
        let keep_lossless = store.setting("keep_lossless")?.as_deref() == Some("true");
        for (c, ch) in audio.iter().enumerate() {
            sink.progress("transcode", c, audio.len());
            let pcm = dsp::f32_to_i16(ch);
            let ogg = encode_ogg_opus(&pcm, quality)?;
            // Verify before deleting the lossless source.
            let back = decode_ogg_opus(&ogg)?;
            if back.len() != pcm.len() {
                return Err(DictateError::Internal("opus verification failed".into()));
            }
            let sealed = seal_file_bytes(&key, &ogg, id.to_string().as_bytes())?;
            write_atomic(&paths.opus(id, c), &sealed)?;
        }
        if store.setting("listen_cleanup")?.as_deref() != Some("false") {
            sink.progress("transcode", audio.len(), audio.len() + 1);
            let clean = listening_copy(&audio, engines.denoiser.as_deref_mut());
            let ogg = encode_ogg_opus(&dsp::f32_to_i16(&clean), quality)?;
            let sealed = seal_file_bytes(&key, &ogg, id.to_string().as_bytes())?;
            write_atomic(&paths.clean_opus(id), &sealed)?;
        }
        if !keep_lossless {
            std::fs::remove_file(paths.spool(id))?;
        }
        store.upsert_job(id, "transcode", JobStatus::Done, None, None)?;
        sink.stage_done("transcode", false, None);
    }
    Ok(true)
}

/// Clear stage results so `finalize` re-runs them (e.g. after a model upgrade).
/// Record that finalisation could not start (e.g. models failed to load) so
/// the session moves to NeedsAttention instead of staying in Finalizing.
pub fn mark_failed(store: &mut Store, id: SessionId, err: &DictateError) {
    let code = err.code().to_string();
    let _ = store.upsert_job(id, "asr", JobStatus::Failed, None, Some(&code));
    if let Ok(s) = store.session(id) {
        if s.state == SessionState::Recovering {
            let _ = store.transition(id, Transition::RecoveryComplete, serde_json::json!({}));
        }
    }
    let _ = store.transition(
        id,
        Transition::JobsFailed,
        serde_json::json!({ "code": code }),
    );
}

pub fn reset_stages(store: &Store, id: SessionId, from: &str) -> Result<()> {
    // New speaker labels: roles chosen for the old ones no longer apply.
    if from == "diarize" {
        store.set_speaker_roles(id, None)?;
    }
    let mut on = false;
    for s in STAGES {
        if *s == from {
            on = true;
        }
        if on && *s != "transcode" {
            store.upsert_job(id, s, JobStatus::Pending, None, None)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filler_words_go_and_sentences_stay_intact() {
        let mut w: Vec<Word> = "Um, so the, uh, reactor is safe, um. Uh what next? Mhm."
            .split(' ')
            .enumerate()
            .map(|(i, t)| Word::new(t, i as u64 * 100, i as u64 * 100 + 90, 0.9))
            .collect();
        remove_fillers(&mut w);
        let t: Vec<&str> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(t.join(" "), "So the reactor is safe. What next? Mhm.");
    }
}
