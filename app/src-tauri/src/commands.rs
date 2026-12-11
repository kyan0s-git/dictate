//! Tauri commands. Each is a thin wrapper over `dictate-service`; blocking
//! work runs on the blocking thread pool so the UI never stalls.

use crate::state::{lock, ActiveRecording, AppState, Cmd, UiError};
use dictate_core::{DictateError, Result, SessionId, Tier, TranscriptKind};
use dictate_service::export::{self, ExportInput, Format};
use dictate_service::installer::{self, HttpFetch};
use dictate_service::live::LiveCaptions;
use dictate_service::masterkey::{self, KeySource, Unlock};
use dictate_service::power::{BatterySetting, PowerStatus};
use dictate_service::queue::{FinalizeQueue, QueueHost};
use dictate_service::{import, Service, SessionDetail};
use dictate_store::{Policy, Redaction, SearchHit, SessionRow, WorkspaceRow};
use dictate_worker::models::{defaults_for, ModelEntry};
use dictate_worker::paths::AppPaths;
use dictate_worker::supervisor::WorkerConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

fn parse_id(s: &str) -> Result<SessionId> {
    s.parse()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Cmd<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| UiError::from(DictateError::Internal(e.to_string())))?
        .map_err(UiError::from)
}

// ---- status & unlock --------------------------------------------------------

#[derive(Serialize)]
pub struct AppStatus {
    version: &'static str,
    locked: bool,
    needs_passphrase: bool,
    first_run: bool,
    key_source: Option<KeySource>,
    tier: Option<Tier>,
    demo_mode: bool,
    recording: Option<String>,
    queue_len: usize,
}

/// Called by the UI on start. Opens the library with the OS keychain when
/// possible; otherwise the UI asks for a passphrase and calls `unlock`.
#[tauri::command]
pub async fn app_status(app: AppHandle, state: State<'_, AppState>) -> Cmd<AppStatus> {
    let mut needs_passphrase = false;
    let mut first_run = false;
    if state.svc().is_err() {
        #[cfg(feature = "os-keyring")]
        let ks = dictate_crypto::keystore::OsKeyStore::new("dev.dictate.app");
        #[cfg(feature = "os-keyring")]
        let ks_ref: Option<&dyn dictate_crypto::KeyStore> = Some(&ks);
        #[cfg(not(feature = "os-keyring"))]
        let ks_ref: Option<&dyn dictate_crypto::KeyStore> = None;
        first_run = !state.data_dir.join("dictate.db").exists();
        match masterkey::open(&state.data_dir, ks_ref)? {
            Unlock::Ready(key, src) => open_library(&app, &state, key, src)?,
            Unlock::NeedsPassphrase { first_run: f } => {
                needs_passphrase = true;
                first_run = f;
            }
        }
    }
    let locked = state.svc().is_err();
    if let Ok(svc) = state.svc() {
        // Onboarding is shown until the user finishes or skips it once.
        first_run = svc.store()?.setting("onboarded")?.as_deref() != Some("true");
    }
    Ok(AppStatus {
        version: env!("CARGO_PKG_VERSION"),
        locked,
        needs_passphrase,
        first_run,
        key_source: *lock(&state.key_source)?,
        tier: if locked { None } else { state.tier().ok() },
        demo_mode: state.demo_mode(),
        recording: recording_id(&state),
        queue_len: lock(&state.queue)?.as_ref().map_or(0, FinalizeQueue::len),
    })
}

#[cfg(feature = "capture")]
fn recording_id(state: &AppState) -> Option<String> {
    state
        .recording
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|r| r.handle.id.to_string()))
}
#[cfg(not(feature = "capture"))]
fn recording_id(_: &AppState) -> Option<String> {
    None
}

#[tauri::command]
pub async fn unlock(app: AppHandle, state: State<'_, AppState>, passphrase: String) -> Cmd<()> {
    let dir = state.data_dir.clone();
    let key = blocking(move || masterkey::unlock_with_passphrase(&dir, &passphrase)).await?;
    open_library(&app, &state, key, KeySource::Passphrase)?;
    Ok(())
}

fn open_library(
    app: &AppHandle,
    state: &AppState,
    key: dictate_crypto::Key,
    src: KeySource,
) -> Result<()> {
    let svc = Arc::new(Service::open(AppPaths::new(&state.data_dir), key)?);
    let report = svc.on_launch()?;
    *state
        .svc
        .write()
        .map_err(|_| DictateError::Internal("state lock poisoned".into()))? = Some(svc.clone());
    *lock(&state.key_source)? = Some(src);

    restart_queue(app, state, &report.to_finalize)?;
    let _ = app.emit("launch://report", &report);
    Ok(())
}

/// Update the sync folder for these sessions in the background, if one is
/// set (Settings → Sync). Problems are reported to the window, never fatal.
fn resync(app: &AppHandle, svc: &Arc<Service>, ids: Vec<SessionId>) {
    let (app, svc) = (app.clone(), svc.clone());
    std::thread::spawn(move || match svc.sync(Some(&ids)) {
        Ok(rep) => {
            if let Some(e) = rep.git_error {
                let _ = app.emit("sync://error", e);
            }
        }
        Err(e) => {
            let _ = app.emit("sync://error", e.to_string());
        }
    });
}

/// Write every finished recording to the sync folder now.
#[tauri::command]
pub async fn sync_now(state: State<'_, AppState>) -> Cmd<dictate_service::sync::SyncReport> {
    let svc = state.svc()?;
    blocking(move || svc.sync(None)).await
}

/// (Re)start the finalisation queue. The worker reads tier, demo mode and
/// installed models when it starts, so this runs after any of them change.
/// A job already running in the old worker finishes first.
fn restart_queue(app: &AppHandle, state: &AppState, enqueue: &[SessionId]) -> Result<()> {
    let svc = state.svc()?;
    let profile = state.profile()?;
    // Settings → Advanced can cap the processing threads.
    let cap = svc
        .store()?
        .setting("max_threads")?
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(usize::MAX);
    let cfg = WorkerConfig {
        exe: AppState::worker_exe()?,
        data_dir: state.data_dir.clone(),
        master_key_hex: hex::encode(svc.master().as_bytes()),
        tier: state.tier()?,
        threads: profile.perf_threads(false).min(cap),
        low_power_threads: profile.low_power_threads().min(cap),
        demo_mode: state.demo_mode(),
        profile: dictate_core::Profile::Efficient,
    };
    let h = app.clone();
    let host: Arc<dyn QueueHost> = svc.clone();
    let sync_svc = svc.clone();
    let queue = FinalizeQueue::spawn(cfg, host, move |ev| {
        let _ = h.emit("queue://event", &ev);
        if let dictate_service::queue::QueueEvent::Worker {
            event:
                dictate_worker::protocol::Event::Finished {
                    session_id,
                    ok: true,
                    yielded: false,
                    ..
                },
        } = &ev
        {
            resync(&h, &sync_svc, vec![*session_id]);
        }
    });
    let mut q = lock(&state.queue)?;
    // Sessions still waiting in the old queue move to the new one.
    let carried = q
        .as_ref()
        .map(FinalizeQueue::pending_ids)
        .unwrap_or_default();
    for id in carried.iter().chain(enqueue) {
        queue.enqueue(*id);
    }
    *q = Some(queue);
    Ok(())
}

// ---- power ------------------------------------------------------------------

#[derive(Serialize)]
pub struct PowerInfo {
    status: PowerStatus,
    setting: BatterySetting,
    /// The engine transcription uses on this machine: "neural_engine" or "cpu".
    engine: &'static str,
}

/// Current power source and policy (Settings → Power). Also re-checks the
/// queue, so the UI calls it when the window comes to the front.
#[tauri::command]
pub fn power_status(state: State<'_, AppState>) -> Cmd<PowerInfo> {
    let svc = state.svc()?;
    if let Some(q) = lock(&state.queue)?.as_ref() {
        q.recheck();
    }
    let engine = if dictate_worker::engines::neural_engine_ready(&svc.paths) {
        "neural_engine"
    } else {
        "cpu"
    };
    Ok(PowerInfo {
        status: dictate_service::power::read(),
        setting: svc.battery_setting(),
        engine,
    })
}

/// "Process now": start this session as soon as the worker is free, even
/// on battery with "Wait until plugged in", or if it was set aside.
#[tauri::command]
pub fn process_now(state: State<'_, AppState>, id: String) -> Cmd<()> {
    let sid = parse_id(&id)?;
    if let Some(q) = lock(&state.queue)?.as_ref() {
        q.process_now(sid);
    }
    Ok(())
}

/// "Process later": set a queued or processing session aside until
/// "Process now" (a running job stops after its current stage).
#[tauri::command]
pub fn process_later(state: State<'_, AppState>, id: String) -> Cmd<()> {
    let sid = parse_id(&id)?;
    let st = state.svc()?.store()?.session(sid)?.state;
    use dictate_core::SessionState as S;
    if !matches!(st, S::Finalizing | S::Recovering | S::Waiting) {
        return Err(
            DictateError::Policy("this session is not waiting to be processed".into()).into(),
        );
    }
    if let Some(q) = lock(&state.queue)?.as_ref() {
        q.process_later(sid);
    }
    Ok(())
}

/// Whether processing is paused, and what it was working on.
#[derive(Serialize)]
pub struct ProcessingStatus {
    paused: bool,
    running: Option<SessionId>,
}

fn processing_status_of(state: &AppState) -> Result<ProcessingStatus> {
    let q = lock(&state.queue)?;
    Ok(ProcessingStatus {
        paused: q.as_ref().is_some_and(FinalizeQueue::is_paused),
        running: q.as_ref().and_then(FinalizeQueue::running),
    })
}

#[tauri::command]
pub fn processing_status(state: State<'_, AppState>) -> Cmd<ProcessingStatus> {
    Ok(processing_status_of(&state)?)
}

/// Pause (true) or resume (false) all processing. A paused job keeps its
/// place and its loaded models; the choice survives a restart.
#[tauri::command]
pub fn set_processing_paused(
    app: AppHandle,
    state: State<'_, AppState>,
    paused: bool,
) -> Cmd<ProcessingStatus> {
    if let Some(q) = lock(&state.queue)?.as_ref() {
        if paused {
            q.pause();
        } else {
            q.resume();
        }
    } else {
        return Err(DictateError::Policy("processing has not started yet".into()).into());
    }
    let st = processing_status_of(&state)?;
    let _ = app.emit(
        "queue://event",
        serde_json::json!({ "type": "paused", "paused": st.paused }),
    );
    Ok(st)
}

#[tauri::command]
pub fn set_tier(app: AppHandle, state: State<'_, AppState>, tier: Option<Tier>) -> Cmd<()> {
    let svc = state.svc()?;
    let v = match tier {
        Some(Tier::A) => "A",
        Some(Tier::B) => "B",
        Some(Tier::C) => "C",
        None => "",
    };
    svc.store()?.set_setting("tier", v)?;
    restart_queue(&app, &state, &[])?;
    Ok(())
}

// ---- workspaces -------------------------------------------------------------

#[tauri::command]
pub fn list_workspaces(state: State<'_, AppState>) -> Cmd<Vec<WorkspaceRow>> {
    Ok(state.svc()?.store()?.workspaces()?)
}

#[tauri::command]
pub fn create_workspace(
    state: State<'_, AppState>,
    name: String,
    kind: String,
    policy: Option<Policy>,
) -> Cmd<WorkspaceRow> {
    Ok(state
        .svc()?
        .store()?
        .create_workspace(&name, &kind, &policy.unwrap_or_default())?)
}

#[tauri::command]
pub fn update_workspace(
    state: State<'_, AppState>,
    workspace_id: String,
    name: String,
    kind: String,
) -> Cmd<()> {
    if name.trim().is_empty() {
        return Err(DictateError::Policy("a workspace needs a name".into()).into());
    }
    Ok(state
        .svc()?
        .store()?
        .update_workspace(&workspace_id, &name, &kind)?)
}

/// Delete a workspace; its recordings move to `move_to`, or are deleted.
#[tauri::command]
pub fn delete_workspace(
    state: State<'_, AppState>,
    workspace_id: String,
    move_to: Option<String>,
) -> Cmd<()> {
    let svc = state.svc()?;
    let ids = svc.store()?.workspace_session_ids(&workspace_id)?;
    if move_to.is_none() {
        refuse_if_recording(&state, &ids)?;
        if let Some(q) = lock(&state.queue)?.as_ref() {
            for id in &ids {
                q.remove(*id);
            }
        }
    }
    svc.delete_workspace(&workspace_id, move_to.as_deref())?;
    Ok(())
}

fn refuse_if_recording(state: &State<'_, AppState>, ids: &[SessionId]) -> Cmd<()> {
    if let Some(r) = recording_id(state) {
        if ids.iter().any(|i| i.to_string() == r) {
            return Err(DictateError::Policy("stop the recording first".into()).into());
        }
    }
    Ok(())
}

/// Move recordings to another workspace.
#[tauri::command]
pub fn move_sessions(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<String>,
    workspace_id: String,
) -> Cmd<()> {
    let svc = state.svc()?;
    let ids = ids
        .iter()
        .map(|i| parse_id(i))
        .collect::<Result<Vec<_>, _>>()?;
    for id in &ids {
        svc.store()?.move_session(*id, &workspace_id)?;
    }
    resync(&app, &svc, ids);
    Ok(())
}

/// Delete several recordings at once.
#[tauri::command]
pub fn delete_sessions(state: State<'_, AppState>, ids: Vec<String>) -> Cmd<()> {
    let ids = ids
        .iter()
        .map(|i| parse_id(i))
        .collect::<Result<Vec<_>, _>>()?;
    refuse_if_recording(&state, &ids)?;
    let svc = state.svc()?;
    for id in ids {
        if let Some(q) = lock(&state.queue)?.as_ref() {
            q.remove(id);
        }
        svc.delete_session(id)?;
    }
    Ok(())
}

#[tauri::command]
pub fn set_workspace_policy(
    state: State<'_, AppState>,
    workspace_id: String,
    policy: Policy,
) -> Cmd<()> {
    let svc = state.svc()?;
    let st = svc.store()?;
    st.set_workspace_policy(&workspace_id, &policy)?;
    st.audit("user", "workspace.policy", &workspace_id)?;
    Ok(())
}

// ---- sessions ---------------------------------------------------------------

#[tauri::command]
pub fn list_sessions(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
) -> Cmd<Vec<SessionRow>> {
    Ok(state
        .svc()?
        .store()?
        .list_sessions(workspace_id.as_deref())?)
}

#[tauri::command]
pub async fn session_detail(state: State<'_, AppState>, id: String) -> Cmd<SessionDetail> {
    let svc = state.svc()?;
    blocking(move || svc.detail(parse_id(&id)?)).await
}

#[tauri::command]
pub fn search(state: State<'_, AppState>, query: String) -> Cmd<Vec<SearchHit>> {
    Ok(state.svc()?.store()?.search(&query, 50)?)
}

#[tauri::command]
pub fn rename_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    title: String,
) -> Cmd<()> {
    let sid = parse_id(&id)?;
    let svc = state.svc()?;
    svc.store()?
        .update_session_meta(sid, Some(title.trim()), None, None)?;
    resync(&app, &svc, vec![sid]);
    Ok(())
}

#[tauri::command]
pub fn set_tags(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    tags: Vec<String>,
) -> Cmd<()> {
    let sid = parse_id(&id)?;
    let svc = state.svc()?;
    svc.store()?.set_tags(sid, &tags)?;
    resync(&app, &svc, vec![sid]);
    Ok(())
}

#[tauri::command]
pub fn rename_speaker(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    label: u32,
    name: String,
) -> Cmd<()> {
    let sid = parse_id(&id)?;
    let svc = state.svc()?;
    svc.store()?.rename_speaker(sid, label, name.trim())?;
    resync(&app, &svc, vec![sid]);
    Ok(())
}

/// How much a speaker counts in the notes (main speaker, normal, left
/// out); the notes are regenerated.
#[tauri::command]
pub fn set_speaker_priority(
    state: State<'_, AppState>,
    id: String,
    label: u32,
    priority: dictate_service::SpeakerPriority,
) -> Cmd<()> {
    state
        .svc()?
        .set_speaker_priority(parse_id(&id)?, label, priority)?;
    rerun(state, id, "notes".into())
}

#[tauri::command]
pub fn list_templates() -> Vec<(String, String)> {
    dictate_llm::Template::builtin_ids()
        .iter()
        .filter_map(|id| dictate_llm::Template::builtin(id).map(|t| (t.id, t.name)))
        .collect()
}

/// Choose the notes template; regenerates notes if the session is ready.
#[tauri::command]
pub fn set_template(state: State<'_, AppState>, id: String, template: String) -> Cmd<()> {
    if dictate_llm::Template::builtin(&template).is_none() {
        return Err(DictateError::NotFound("template".into()).into());
    }
    let sid = parse_id(&id)?;
    state
        .svc()?
        .store()?
        .set_setting(&format!("template:{sid}"), &template)?;
    rerun(state, id, "notes".into())
}

/// Re-run finalisation from a stage (e.g. after renaming speakers, changing
/// vocabulary or template, or installing a better model).
#[tauri::command]
pub fn rerun(state: State<'_, AppState>, id: String, from: String) -> Cmd<()> {
    let sid = parse_id(&id)?;
    if !dictate_worker::pipeline::STAGES.contains(&from.as_str()) {
        return Err(DictateError::NotFound("stage".into()).into());
    }
    let svc = state.svc()?;
    {
        let st = svc.store()?;
        let s = st.session(sid)?;
        if !matches!(
            s.state,
            dictate_core::SessionState::Ready | dictate_core::SessionState::NeedsAttention
        ) {
            return Err(
                DictateError::Policy("this session is still being processed".into()).into(),
            );
        }
        dictate_worker::pipeline::reset_stages(&st, sid, &from)?;
    }
    if let Some(q) = lock(&state.queue)?.as_ref() {
        q.enqueue(sid);
    }
    Ok(())
}

#[tauri::command]
pub fn delete_session(state: State<'_, AppState>, id: String) -> Cmd<()> {
    let sid = parse_id(&id)?;
    if recording_id(&state).as_deref() == Some(id.as_str()) {
        return Err(DictateError::Policy("stop the recording first".into()).into());
    }
    if let Some(q) = lock(&state.queue)?.as_ref() {
        q.remove(sid);
    }
    Ok(state.svc()?.delete_session(sid)?)
}

/// Correct a word or phrase throughout a recording's transcript and notes.
#[tauri::command]
pub async fn replace_in_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    find: String,
    replace: String,
    remember: bool,
) -> Cmd<usize> {
    let sid = parse_id(&id)?;
    let svc = state.svc()?;
    let s2 = svc.clone();
    let n = blocking(move || s2.replace_in_session(sid, &find, &replace, remember)).await?;
    if n > 0 {
        resync(&app, &svc, vec![sid]);
    }
    Ok(n)
}

#[derive(Deserialize)]
pub struct ExportReq {
    id: String,
    format: Format,
    path: PathBuf,
}

#[tauri::command]
pub async fn export_session(state: State<'_, AppState>, req: ExportReq) -> Cmd<()> {
    let svc = state.svc()?;
    blocking(move || {
        let sid = parse_id(&req.id)?;
        let det = svc.detail(sid)?;
        let doc = det
            .transcript
            .ok_or_else(|| DictateError::NotFound("transcript".into()))?;
        let policy = svc.store()?.workspace_policy(&det.session.workspace_id)?;
        let note: Option<dictate_llm::NoteDoc> = det
            .note
            .as_ref()
            .and_then(|n| serde_json::from_value(n.body.clone()).ok());
        let names: HashMap<u32, String> = det.speakers.into_iter().collect();
        let channel_aware = det.session.source == dictate_core::SessionSource::Both;
        let input = ExportInput {
            title: &det.session.title,
            doc: &doc,
            note: note.as_ref(),
            speaker_names: &names,
            channel_aware,
            redact: policy.redaction != Redaction::Off,
        };
        let body = export::export(req.format, &input);
        let mut path = req.path;
        if path.extension().is_none() {
            path.set_extension(req.format.extension());
        }
        std::fs::write(&path, body)?;
        svc.store()?.audit(
            "user",
            "session.export",
            &format!("{sid} {}", req.format.extension()),
        )?;
        Ok(())
    })
    .await
}

/// Decrypted audio as an in-memory WAV for the player.
#[tauri::command]
pub async fn session_audio(
    state: State<'_, AppState>,
    id: String,
    clean: Option<bool>,
) -> Cmd<tauri::ipc::Response> {
    let svc = state.svc()?;
    let clean = clean.unwrap_or(false);
    let wav = blocking(move || svc.playback_wav(parse_id(&id)?, clean)).await?;
    Ok(tauri::ipc::Response::new(wav))
}

// ---- recording --------------------------------------------------------------

#[derive(Serialize)]
pub struct Device {
    name: String,
    is_default: bool,
    is_loopback: bool,
}

#[tauri::command]
pub fn list_devices() -> Cmd<Vec<Device>> {
    #[cfg(feature = "capture")]
    {
        Ok(dictate_service::capture_loop::list_devices()?
            .into_iter()
            .map(|d| Device {
                name: d.name,
                is_default: d.is_default,
                is_loopback: d.is_loopback,
            })
            .collect())
    }
    #[cfg(not(feature = "capture"))]
    {
        Ok(Vec::new())
    }
}

#[derive(Serialize)]
pub struct SystemAudio {
    supported: bool,
    note: String,
}

/// Whether this computer can record system audio (macOS needs 14.6+).
#[tauri::command]
pub fn system_audio_support() -> Cmd<SystemAudio> {
    #[cfg(feature = "capture")]
    {
        let s = dictate_service::capture_loop::system_audio_support();
        Ok(SystemAudio {
            supported: s.supported,
            note: s.note,
        })
    }
    #[cfg(not(feature = "capture"))]
    {
        Ok(SystemAudio {
            supported: false,
            note: "This build cannot record.".into(),
        })
    }
}

#[derive(Deserialize)]
pub struct StartReq {
    workspace_id: String,
    title: String,
    /// Use the microphone (`mic_device` None = default device).
    use_mic: bool,
    mic_device: Option<String>,
    /// System-audio device (loopback / monitor), if any.
    system_device: Option<String>,
    live_captions: bool,
}

#[cfg(feature = "capture")]
#[tauri::command]
pub fn start_recording(app: AppHandle, state: State<'_, AppState>, req: StartReq) -> Cmd<String> {
    use dictate_service::capture_loop::{self, Sources};

    let svc = state.svc()?;
    let mut rec = lock(&state.recording)?;
    if rec.is_some() {
        return Err(DictateError::Policy("a recording is already in progress".into()).into());
    }
    let (live, live_model) = if req.live_captions {
        let paths = svc.paths.clone();
        let tier = state.tier()?;
        let threads = state.profile()?.live_threads();
        let demo = state.demo_mode();
        let language = svc.store()?.setting("language")?;
        let h = app.clone();
        let model = dictate_worker::engines::installed(&paths)
            .into_iter()
            .find(|m| m.entry.role == dictate_worker::models::Role::LiveAsr)
            .map_or_else(|| "live".to_string(), |m| m.entry.id);
        let lc = LiveCaptions::spawn(
            move || dictate_worker::engines::load_live_asr(&paths, tier, threads, demo),
            dictate_asr::DecodeOptions {
                language,
                hotwords: Vec::new(),
            },
            move |c| {
                let _ = h.emit("captions://caption", caption_json(&c));
            },
        );
        (Some(lc), model)
    } else {
        (None, String::new())
    };
    let sources = Sources {
        mic: req.use_mic.then_some(req.mic_device),
        system: req.system_device,
    };
    let h = app.clone();
    let h2 = app.clone();
    let handle = capture_loop::start(
        svc,
        req.workspace_id,
        if req.title.trim().is_empty() {
            "Untitled recording".into()
        } else {
            req.title
        },
        sources,
        live.as_ref().and_then(LiveCaptions::sender),
        move |s| {
            let _ = h.emit("recorder://status", s);
        },
        move |res| {
            // Stopped by itself (disk full / write failure): finish up.
            let state = h2.state::<AppState>();
            let id = res.as_ref().ok().copied();
            if let Ok(mut g) = state.recording.lock() {
                if let Some(r) = g.take() {
                    finish_recording(&state, r.live, &r.live_model, id);
                }
            }
            let payload = match res {
                Ok(i) => serde_json::json!({ "id": i.to_string() }),
                Err(e) => serde_json::json!({ "error": UiError::from(e) }),
            };
            let _ = h2.emit("recorder://ended", payload);
        },
    )?;
    let id = handle.id.to_string();
    *rec = Some(ActiveRecording {
        handle,
        live,
        live_model,
    });
    Ok(id)
}

#[cfg(not(feature = "capture"))]
#[tauri::command]
pub fn start_recording(_req: StartReq) -> Cmd<String> {
    Err(DictateError::Device("this build has no audio capture".into()).into())
}

fn caption_json(c: &dictate_asr::live::Caption) -> serde_json::Value {
    match c {
        dictate_asr::live::Caption::Partial { start_ms, text } => {
            serde_json::json!({ "kind": "partial", "start_ms": start_ms, "text": text })
        }
        dictate_asr::live::Caption::Final { words } => serde_json::json!({
            "kind": "final",
            "start_ms": words.first().map_or(0, |w| w.start_ms),
            "text": words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "),
        }),
    }
}

/// Save the provisional live transcript (if any) and queue finalisation.
#[cfg(feature = "capture")]
fn finish_recording(
    state: &AppState,
    live: Option<LiveCaptions>,
    live_model: &str,
    id: Option<SessionId>,
) {
    let doc = live.map(|l| l.finish(live_model));
    let Some(id) = id else { return };
    if let (Some(doc), Ok(svc)) = (doc, state.svc()) {
        if !doc.segments.is_empty() {
            if let Ok(mut st) = svc.store() {
                if let Err(e) = st.save_transcript(id, TranscriptKind::Live, &doc) {
                    tracing::warn!(code = %e.code(), "could not save live transcript");
                }
            }
        }
    }
    let later = state
        .svc()
        .ok()
        .and_then(|s| s.store().ok()?.setting("auto_process").ok().flatten())
        .as_deref()
        == Some("false");
    if let Ok(g) = state.queue.lock() {
        if let Some(q) = g.as_ref() {
            q.enqueue(id);
            if later {
                q.process_later(id);
            }
        }
    }
}

#[cfg(feature = "capture")]
#[tauri::command]
pub fn pause_recording(state: State<'_, AppState>) -> Cmd<()> {
    if let Some(r) = lock(&state.recording)?.as_ref() {
        r.handle.pause();
    }
    Ok(())
}

#[cfg(feature = "capture")]
#[tauri::command]
pub fn resume_recording(state: State<'_, AppState>) -> Cmd<()> {
    if let Some(r) = lock(&state.recording)?.as_ref() {
        r.handle.resume();
    }
    Ok(())
}

#[cfg(feature = "capture")]
#[tauri::command]
pub fn mark(state: State<'_, AppState>, label: String) -> Cmd<u64> {
    let g = lock(&state.recording)?;
    let r = g
        .as_ref()
        .ok_or_else(|| DictateError::NotFound("recording".into()))?;
    Ok(r.handle.mark(&label)?)
}

#[cfg(feature = "capture")]
#[tauri::command]
pub async fn stop_recording(state: State<'_, AppState>) -> Cmd<String> {
    let r = lock(&state.recording)?
        .take()
        .ok_or_else(|| DictateError::NotFound("recording".into()))?;
    let ActiveRecording {
        handle,
        live,
        live_model,
    } = r;
    let id = blocking(move || handle.stop()).await?;
    finish_recording(&state, live, &live_model, Some(id));
    Ok(id.to_string())
}

#[cfg(not(feature = "capture"))]
#[tauri::command]
pub fn pause_recording() -> Cmd<()> {
    Ok(())
}
#[cfg(not(feature = "capture"))]
#[tauri::command]
pub fn resume_recording() -> Cmd<()> {
    Ok(())
}
#[cfg(not(feature = "capture"))]
#[tauri::command]
pub fn mark(_label: String) -> Cmd<u64> {
    Err(DictateError::NotFound("recording".into()).into())
}
#[cfg(not(feature = "capture"))]
#[tauri::command]
pub fn stop_recording() -> Cmd<String> {
    Err(DictateError::NotFound("recording".into()).into())
}

// ---- import -----------------------------------------------------------------

#[tauri::command]
pub async fn import_files(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: String,
    paths: Vec<PathBuf>,
) -> Cmd<Vec<String>> {
    let svc = state.svc()?;
    let h = app.clone();
    let ids = blocking(move || {
        let mut ids = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let _ = h.emit("import://progress", serde_json::json!({ "index": i, "total": paths.len(), "file": p.file_name().map(|n| n.to_string_lossy().into_owned()) }));
            match import::import_file(&svc, &workspace_id, p) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    let _ = h.emit("import://error", serde_json::json!({ "file": p.file_name().map(|n| n.to_string_lossy().into_owned()), "error": UiError::from(e) }));
                }
            }
        }
        Ok(ids)
    })
    .await?;
    if let Some(q) = lock(&state.queue)?.as_ref() {
        for id in &ids {
            q.enqueue(*id);
        }
    }
    Ok(ids.iter().map(ToString::to_string).collect())
}

// ---- models -----------------------------------------------------------------

#[derive(Serialize)]
pub struct CatalogEntry {
    #[serde(flatten)]
    entry: ModelEntry,
    size: u64,
    installed: bool,
    recommended: bool,
    installing: bool,
}

#[tauri::command]
pub fn models_catalog(state: State<'_, AppState>) -> Cmd<Vec<CatalogEntry>> {
    let svc = state.svc()?;
    let manifest = installer::bundled_manifest()?;
    let tier = state.tier()?;
    let lang = svc
        .store()?
        .setting("language")?
        .unwrap_or_else(|| "en".into());
    let rec: Vec<String> = defaults_for(&manifest, tier, &lang)
        .into_iter()
        .map(|e| e.id.clone())
        .collect();
    let installed: Vec<String> = dictate_worker::engines::installed(&svc.paths)
        .into_iter()
        .map(|m| m.entry.id)
        .collect();
    let installing: Vec<String> = lock(&state.installs)?.keys().cloned().collect();
    Ok(manifest
        .models
        .into_iter()
        .map(|e| CatalogEntry {
            size: e.total_size(),
            installed: installed.contains(&e.id),
            recommended: rec.contains(&e.id),
            installing: installing.contains(&e.id),
            entry: e,
        })
        .collect())
}

#[tauri::command]
pub async fn install_model(app: AppHandle, state: State<'_, AppState>, id: String) -> Cmd<()> {
    let svc = state.svc()?;
    let entry = installer::bundled_manifest()?
        .models
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| DictateError::NotFound("model".into()))?;
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut g = lock(&state.installs)?;
        if g.contains_key(&id) {
            return Ok(());
        }
        g.insert(id.clone(), cancel.clone());
    }
    let h = app.clone();
    let mid = id.clone();
    let res = blocking(move || {
        let fetch = HttpFetch::default();
        installer::install(&svc.paths, &entry, &fetch, &cancel, &mut |p| {
            let _ = h.emit(
                "models://progress",
                serde_json::json!({ "id": mid, "done": p.done_bytes, "total": p.total_bytes }),
            );
        })?;
        svc.store()?.audit("user", "model.install", &entry.id)?;
        Ok(())
    })
    .await;
    lock(&state.installs)?.remove(&id);
    if res.is_ok() {
        restart_queue(&app, &state, &[])?;
    }
    let _ = app.emit(
        "models://done",
        serde_json::json!({ "id": id, "ok": res.is_ok() }),
    );
    res
}

#[tauri::command]
pub fn cancel_install(state: State<'_, AppState>, id: String) -> Cmd<()> {
    if let Some(c) = lock(&state.installs)?.get(&id) {
        c.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
pub fn remove_model(app: AppHandle, state: State<'_, AppState>, id: String) -> Cmd<()> {
    let svc = state.svc()?;
    installer::uninstall(&svc.paths, &id)?;
    svc.store()?.audit("user", "model.remove", &id)?;
    restart_queue(&app, &state, &[])?;
    Ok(())
}

// ---- settings, audit, backup ------------------------------------------------

/// Settings the UI may read and write. Anything else is rejected.
const SETTINGS: &[&str] = &[
    "onboarded",
    "language",
    "opus_quality",
    "keep_lossless",
    "demo_mode",
    "tier",
    "live_captions",
    "theme",
    "power_on_battery",
    "auto_process",
    "listen_cleanup",
    "sync_dir",
    "sync_git",
    "sync_push",
    "default_template",
    "remove_fillers",
    "max_threads",
];

fn setting_allowed(k: &str) -> bool {
    SETTINGS.contains(&k) || k.starts_with("vocab:") || k.starts_with("speakers:")
}

#[tauri::command]
pub fn get_settings(
    state: State<'_, AppState>,
    keys: Vec<String>,
) -> Cmd<HashMap<String, Option<String>>> {
    let svc = state.svc()?;
    let st = svc.store()?;
    let mut out = HashMap::new();
    for k in keys.into_iter().filter(|k| setting_allowed(k)) {
        let v = st.setting(&k)?;
        out.insert(k, v);
    }
    Ok(out)
}

#[tauri::command]
pub fn set_setting(
    app: AppHandle,
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Cmd<()> {
    if !setting_allowed(&key) {
        return Err(DictateError::Policy(format!("unknown setting {key}")).into());
    }
    let svc = state.svc()?;
    {
        let st = svc.store()?;
        st.set_setting(&key, &value)?;
        st.audit("user", "setting.change", &key)?;
    }
    if key == "demo_mode" || key == "tier" || key == "max_threads" {
        restart_queue(&app, &state, &[])?;
    } else if key == "power_on_battery" {
        if let Some(q) = lock(&state.queue)?.as_ref() {
            q.recheck();
        }
    }
    Ok(())
}

#[tauri::command]
pub fn audit_log(state: State<'_, AppState>) -> Cmd<serde_json::Value> {
    let svc = state.svc()?;
    let st = svc.store()?;
    let log = st.audit_log()?;
    let first_bad = dictate_crypto::AuditChain::verify(&log);
    Ok(
        serde_json::json!({ "records": log, "chain_ok": first_bad.is_none(), "first_bad": first_bad }),
    )
}

#[tauri::command]
pub async fn backup_now(state: State<'_, AppState>) -> Cmd<String> {
    let svc = state.svc()?;
    blocking(move || Ok(svc.backup()?.to_string_lossy().into_owned())).await
}
