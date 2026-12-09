//! End-to-end evaluation through the real product path: each file is
//! imported with `import_file` (decode, resample, encrypted spool), finalised
//! by the `dictate-worker` sidecar (VAD, ASR, diarization, alignment, notes),
//! then scored against the reference with `dictate-bench` (WER, DER).
//!
//! ```text
//! cargo run -p dictate-service --example eval -- \
//!     --worker <dir with dictate-worker and dictate-llm-host> \
//!     --models <installed models dir> --sets <dir from make_sets.py> \
//!     [--tier A|B|C] [--threads N] [--cases a,b] [--out results.json]
//!     [--install model-id,model-id]
//! ```
//!
//! `--install` first downloads models with the app's installer (resumable,
//! SHA-256 checked) into the `--models` directory.
//!
//! `--record DEVICE --play CMD` (build with `--features capture`) records
//! each case live instead of importing it: `CMD` (with `{}` replaced by the
//! audio path, e.g. `paplay -d meeting {}`) plays the file into an audio
//! device while the app's capture loop records `DEVICE` through cpal, as in a
//! real recording. `crates/dictate-bench/eval/record-linux.sh` sets this up
//! with a PulseAudio null sink.
//!
//! Builds sets with `crates/dictate-bench/eval/make_sets.py`.

use dictate_align::SpeakerTurn;
use dictate_core::{DictateError, Result, SessionId, SpeakerId, Tier};
use dictate_crypto::Key;
use dictate_service::import::import_file;
use dictate_service::Service;
use dictate_worker::paths::AppPaths;
use dictate_worker::protocol::Event;
use dictate_worker::supervisor::{Supervisor, WorkerConfig};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

struct Args {
    worker: PathBuf,
    models: PathBuf,
    sets: PathBuf,
    tier: Tier,
    threads: usize,
    cases: Option<BTreeSet<String>>,
    out: Option<PathBuf>,
    install: Vec<String>,
    /// (capture device, player command) for live recording.
    record: Option<(String, String)>,
    /// Note template for every case (default: "lecture" for classroom
    /// cases, the workspace's otherwise).
    template: Option<String>,
}

fn arg_err(m: &str) -> DictateError {
    DictateError::Internal(format!("{m}\nusage: eval --worker DIR --models DIR --sets DIR [--tier A|B|C] [--threads N] [--cases a,b] [--template ID] [--out FILE]"))
}

fn parse_args() -> Result<Args> {
    let mut m = BTreeMap::new();
    let v: Vec<String> = std::env::args().skip(1).collect();
    for p in v.chunks(2) {
        match p {
            [k, val] if k.starts_with("--") => {
                m.insert(k.trim_start_matches("--").to_string(), val.clone());
            }
            _ => return Err(arg_err("bad arguments")),
        }
    }
    let path = |k: &str| {
        m.get(k)
            .map(PathBuf::from)
            .ok_or_else(|| arg_err(&format!("missing --{k}")))
    };
    let tier = match m.get("tier").map(String::as_str) {
        None | Some("A") => Tier::A,
        Some("B") => Tier::B,
        Some("C") => Tier::C,
        Some(t) => return Err(arg_err(&format!("unknown tier {t}"))),
    };
    let threads = m
        .get("threads")
        .and_then(|t| t.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get()));
    Ok(Args {
        worker: path("worker")?,
        models: path("models")?,
        sets: path("sets")?,
        tier,
        threads,
        cases: m
            .get("cases")
            .map(|c| c.split(',').map(str::to_string).collect()),
        out: m.get("out").map(PathBuf::from),
        template: m.get("template").cloned(),
        install: m
            .get("install")
            .map(|c| c.split(',').map(str::to_string).collect())
            .unwrap_or_default(),
        record: match (m.get("record"), m.get("play")) {
            (Some(d), Some(p)) => Some((d.clone(), p.clone())),
            (None, None) => None,
            _ => return Err(arg_err("--record and --play go together")),
        },
    })
}

fn main() {
    if let Err(e) = run() {
        eprintln!("eval failed: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let a = parse_args()?;
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(a.sets.join("manifest.json"))?)
            .map_err(|e| DictateError::Internal(format!("manifest: {e}")))?;
    let cases = manifest["cases"].as_array().cloned().unwrap_or_default();

    let tmp = std::env::temp_dir().join(format!("dictate-eval-{}", std::process::id()));
    let paths = AppPaths::new(&tmp);
    paths.ensure()?;
    std::fs::create_dir_all(&a.models)?;
    link_models(&a.models, &paths.models_dir())?;
    install_models(&paths, &a.install)?;
    let key = Key::generate();
    let svc = std::sync::Arc::new(Service::open(paths.clone(), key.clone())?);
    let ws = svc.store()?.ensure_default_workspace()?.id;
    let mut sup = Supervisor::new(WorkerConfig {
        exe: a
            .worker
            .join(format!("dictate-worker{}", std::env::consts::EXE_SUFFIX)),
        data_dir: tmp.clone(),
        master_key_hex: hex::encode(key.as_bytes()),
        tier: a.tier,
        threads: a.threads,
        low_power_threads: a.threads,
        demo_mode: false,
        profile: dictate_core::Profile::Efficient,
    });

    let mut results = Vec::new();
    for c in &cases {
        let name = c["case"].as_str().unwrap_or_default();
        if a.cases.as_ref().is_some_and(|s| !s.contains(name)) {
            continue;
        }
        let audio = a.sets.join(c["audio"].as_str().unwrap_or_default());
        let secs = c["seconds"].as_f64().unwrap_or(0.0);
        eprintln!("== {name} ({secs:.0} s)");
        let r = eval_case(
            &svc,
            &mut sup,
            &ws,
            name,
            a.template.as_deref().or(match c["kind"].as_str() {
                Some("classroom") => Some("lecture"),
                _ => None,
            }),
            &audio,
            &a.sets,
            secs,
            a.record.as_ref(),
        );
        match r {
            Ok(v) => {
                eprintln!("   {}", summary(&v));
                results.push(v);
            }
            Err(e) => {
                eprintln!("   FAILED: {e}");
                results.push(json!({ "case": name, "error": e.to_string() }));
            }
        }
    }
    sup.shutdown();
    let report = json!({
        "tier": format!("{:?}", a.tier),
        "threads": a.threads,
        "results": results,
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    match &a.out {
        Some(p) => std::fs::write(p, text)?,
        None => println!("{text}"),
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

fn install_models(paths: &AppPaths, ids: &[String]) -> Result<()> {
    use dictate_service::installer::{bundled_manifest, install, HttpFetch};
    if ids.is_empty() {
        return Ok(());
    }
    let manifest = bundled_manifest()?;
    let fetch = HttpFetch::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for id in ids {
        let entry = manifest
            .models
            .iter()
            .find(|m| &m.id == id)
            .ok_or_else(|| arg_err(&format!("unknown model {id}")))?;
        eprintln!("installing {id}");
        let t = Instant::now();
        let mut last = 0u64;
        install(paths, entry, &fetch, &cancel, &mut |p| {
            let pct = p.done_bytes * 100 / p.total_bytes.max(1);
            if pct >= last + 25 {
                eprintln!("   {pct}%");
                last = pct;
            }
        })?;
        eprintln!("   installed in {:.0} s", t.elapsed().as_secs_f64());
    }
    Ok(())
}

#[cfg(unix)]
fn link_models(src: &Path, dst: &Path) -> Result<()> {
    if dst.exists() {
        std::fs::remove_dir_all(dst)?;
    }
    std::os::unix::fs::symlink(std::fs::canonicalize(src)?, dst)?;
    Ok(())
}

#[cfg(not(unix))]
fn link_models(_src: &Path, _dst: &Path) -> Result<()> {
    Err(DictateError::Internal(
        "eval links the models directory; run it on Unix".into(),
    ))
}

/// Record `audio` live: start the capture loop on `device`, run the player,
/// then stop one second after it finishes.
#[cfg(feature = "capture")]
fn record_case(
    svc: &std::sync::Arc<Service>,
    ws: &str,
    name: &str,
    audio: &Path,
    device: &str,
    play: &str,
) -> Result<SessionId> {
    use dictate_service::capture_loop::{start, Sources};
    let h = start(
        svc.clone(),
        ws.into(),
        name.into(),
        Sources {
            mic: Some(Some(device.into())),
            system: None,
        },
        None,
        |_| {},
        |r| eprintln!("   recording ended by itself: {:?}", r.err()),
    )?;
    let audio = audio.to_string_lossy();
    let parts: Vec<String> = play
        .split_whitespace()
        .map(|p| p.replace("{}", &audio))
        .collect();
    let (cmd, args) = parts
        .split_first()
        .ok_or_else(|| arg_err("empty --play command"))?;
    let status = std::process::Command::new(cmd).args(args).status()?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    let id = h.stop()?;
    if !status.success() {
        return Err(DictateError::Device(format!("player failed: {status}")));
    }
    Ok(id)
}

#[cfg(not(feature = "capture"))]
fn record_case(
    _svc: &std::sync::Arc<Service>,
    _ws: &str,
    _name: &str,
    _audio: &Path,
    _device: &str,
    _play: &str,
) -> Result<SessionId> {
    Err(arg_err("--record needs: cargo build --features capture"))
}

fn summary(v: &Value) -> String {
    let f = |k: &str| {
        v[k].as_f64()
            .map_or("-".into(), |x| format!("{:.1}%", x * 100.0))
    };
    let roles = if v.get("teacher_time_labelled").is_some() {
        format!(
            "  teacher WER {} (all words {})  teacher time {}  classmates rejected {}",
            f("teacher_wer"),
            f("teacher_wer_all"),
            f("teacher_time_labelled"),
            f("classmate_time_rejected")
        )
    } else {
        String::new()
    };
    format!(
        "WER {}  DER {}  speakers {}/{}  RTF {:.2}  notes: {}{roles}",
        f("wer"),
        f("der"),
        v["speakers_found"],
        v["speakers_ref"],
        v["rtf_total"].as_f64().unwrap_or(0.0),
        v["notes_model"].as_str().unwrap_or("none"),
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_case(
    svc: &std::sync::Arc<Service>,
    sup: &mut Supervisor,
    ws: &str,
    name: &str,
    template: Option<&str>,
    audio: &Path,
    sets: &Path,
    secs: f64,
    record: Option<&(String, String)>,
) -> Result<Value> {
    let t0 = Instant::now();
    let id: SessionId = match record {
        None => import_file(svc, ws, audio)?,
        Some((device, play)) => record_case(svc, ws, name, audio, device, play)?,
    };
    // A live recording takes as long as the audio; only count the rest.
    let import_s = if record.is_some() {
        0.0
    } else {
        t0.elapsed().as_secs_f64()
    };

    // Classroom cases are lectures: the lecture template is what a course
    // workspace uses, and it turns on teacher / classmate roles.
    if let Some(t) = template {
        svc.store()?.set_setting(&format!("template:{id}"), t)?;
    }
    let t1 = Instant::now();
    let mut stages: Vec<Value> = Vec::new();
    let mut last = Instant::now();
    let mut fail: Option<String> = None;
    let ok = sup.finalize(
        id,
        |ev| match ev {
            Event::StageDone {
                stage,
                skipped,
                note,
                ..
            } => {
                stages.push(json!({
                    "stage": stage,
                    "seconds": (last.elapsed().as_secs_f64() * 100.0).round() / 100.0,
                    "skipped": skipped,
                    "note": note,
                }));
                last = Instant::now();
            }
            Event::Finished {
                error_code: Some(c),
                ..
            } => fail = Some(c.clone()),
            _ => {}
        },
        |_| true,
    )?;
    let finalize_s = t1.elapsed().as_secs_f64();
    if ok != (dictate_worker::supervisor::JobEnd::Done { ok: true }) {
        return Err(DictateError::Inference(format!(
            "finalize failed: {}",
            fail.unwrap_or_default()
        )));
    }

    let d = svc.detail(id)?;
    let doc = d
        .transcript
        .ok_or_else(|| DictateError::Internal("no transcript".into()))?;
    let hyp_text: String = doc
        .segments
        .iter()
        .map(|s| s.text())
        .collect::<Vec<_>>()
        .join(" ");
    let mut v = json!({
        "case": name,
        "audio_seconds": secs,
        "import_seconds": round2(import_s),
        "finalize_seconds": round2(finalize_s),
        "rtf_total": round3((import_s + finalize_s) / secs.max(0.001)),
        "stages": stages,
        "models": doc.model_ids,
        "gaps": doc.gaps.len(),
        "notes_model": d.note.as_ref().map(|n| n.model_id.clone()),
        "notes_template": d.note.as_ref().map(|n| n.template.clone()),
        "notes": d.note.as_ref().map(|n| n.body.clone()),
        "hypothesis": hyp_text,
        // Per-stage wall and CPU time, and where transcription ran.
        "energy": d.energy.clone().unwrap_or(Value::Null),
    });

    if let Ok(reference) = std::fs::read_to_string(sets.join(format!("{name}.txt"))) {
        let s = dictate_bench::wer::score(&reference, &hyp_text);
        v["wer"] = json!(round4(s.wer()));
        v["wer_stats"] = serde_json::to_value(s).unwrap_or(Value::Null);
    }

    let hyp_turns: Vec<SpeakerTurn> = doc
        .segments
        .iter()
        .filter_map(|s| {
            s.speaker.map(|sp| SpeakerTurn {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                speaker: sp,
                confidence: 1.0,
            })
        })
        .collect();
    v["hyp_turns"] = json!(hyp_turns
        .iter()
        .map(|t| [t.start_ms, t.end_ms, u64::from(t.speaker.0)])
        .collect::<Vec<_>>());
    let found: BTreeSet<SpeakerId> = hyp_turns.iter().map(|t| t.speaker).collect();
    v["speakers_found"] = json!(found.len());
    v["speakers_ref"] = json!(1);
    if let Ok(t) = std::fs::read_to_string(sets.join(format!("{name}.turns.json"))) {
        let reference: Vec<SpeakerTurn> =
            serde_json::from_str(&t).map_err(|e| DictateError::Internal(format!("turns: {e}")))?;
        let ref_spk: BTreeSet<SpeakerId> = reference.iter().map(|t| t.speaker).collect();
        v["speakers_ref"] = json!(ref_spk.len());
        let s = dictate_bench::der::score(&reference, &hyp_turns, 10, 0);
        let s250 = dictate_bench::der::score(&reference, &hyp_turns, 10, 250);
        v["der"] = json!(round4(s.der()));
        v["der_collar_250ms"] = json!(round4(s250.der()));
        v["der_stats"] = serde_json::to_value(s).unwrap_or(Value::Null);
        // The diarizer's own turns, before words are assigned to speakers:
        // separates diarization error from alignment error.
        if let Some(turns) = diarizer_turns(svc, id)? {
            let d = dictate_bench::der::score(&reference, &turns, 10, 0);
            v["der_diarizer"] = json!(round4(d.der()));
            v["der_diarizer_stats"] = serde_json::to_value(d).unwrap_or(Value::Null);
        }
    }
    if let Ok(r) = std::fs::read_to_string(sets.join(format!("{name}.roles.json"))) {
        score_roles(svc, id, name, sets, &r, &doc, &hyp_turns, &mut v)?;
    }
    if v.get("roles").is_none() {
        if let Some(r) = svc.store()?.setting(&format!("roles:{id}"))? {
            v["roles"] = serde_json::from_str(&r).unwrap_or(Value::Null);
        }
    }
    svc.delete_session(id)?;
    Ok(v)
}

/// Classroom cases: how well the teacher is transcribed and told apart
/// from classmates. `teacher_wer` scores the words the app labelled as the
/// teacher's against the teacher's reference; `teacher_wer_all` scores
/// every hypothesis word against it (side talk then counts as insertions).
/// `teacher_time_labelled` is the share of the teacher's reference speech
/// (10 ms frames) labelled as the teacher; `classmate_time_rejected` the
/// share of classmates' speech, where the teacher is silent, not labelled
/// as the teacher.
#[allow(clippy::too_many_arguments)]
fn score_roles(
    svc: &Service,
    id: SessionId,
    name: &str,
    sets: &Path,
    roles_json: &str,
    doc: &dictate_core::transcript::TranscriptDoc,
    hyp_turns: &[SpeakerTurn],
    v: &mut Value,
) -> Result<()> {
    let roles: Value = serde_json::from_str(roles_json)
        .map_err(|e| DictateError::Internal(format!("roles: {e}")))?;
    let ref_teacher = roles["teacher"].as_u64().unwrap_or(0) as u32;
    let hyp_roles: Option<Value> = svc
        .store()?
        .setting(&format!("roles:{id}"))?
        .and_then(|s| serde_json::from_str(&s).ok());
    let hyp_teacher = hyp_roles
        .as_ref()
        .and_then(|r| r["teacher"].as_u64())
        .map(|t| t as u32);
    v["roles"] = hyp_roles.unwrap_or(Value::Null);
    if let Ok(teacher_ref) = std::fs::read_to_string(sets.join(format!("{name}.teacher.txt"))) {
        let all: String = doc
            .segments
            .iter()
            .map(|s| s.text())
            .collect::<Vec<_>>()
            .join(" ");
        let s = dictate_bench::wer::score(&teacher_ref, &all);
        v["teacher_wer_all"] = json!(round4(s.wer()));
        if let Some(t) = hyp_teacher {
            let mine: String = doc
                .segments
                .iter()
                .filter(|s| s.speaker.is_some_and(|x| x.0 == t))
                .map(|s| s.text())
                .collect::<Vec<_>>()
                .join(" ");
            let s = dictate_bench::wer::score(&teacher_ref, &mine);
            v["teacher_wer"] = json!(round4(s.wer()));
            v["teacher_wer_stats"] = serde_json::to_value(s).unwrap_or(Value::Null);
        }
    }
    let Ok(t) = std::fs::read_to_string(sets.join(format!("{name}.turns.json"))) else {
        return Ok(());
    };
    let reference: Vec<SpeakerTurn> =
        serde_json::from_str(&t).map_err(|e| DictateError::Internal(format!("turns: {e}")))?;
    let frames = reference.iter().map(|t| t.end_ms / 10).max().unwrap_or(0) as usize + 1;
    let mark = |turns: &mut dyn Iterator<Item = &SpeakerTurn>| {
        let mut f = vec![false; frames];
        for t in turns {
            let (a, z) = (
                (t.start_ms / 10) as usize,
                ((t.end_ms / 10) as usize).min(frames),
            );
            f[a.min(z)..z].iter_mut().for_each(|x| *x = true);
        }
        f
    };
    let ref_t = mark(&mut reference.iter().filter(|t| t.speaker.0 == ref_teacher));
    let ref_c = mark(&mut reference.iter().filter(|t| t.speaker.0 != ref_teacher));
    let hyp_t = mark(
        &mut hyp_turns
            .iter()
            .filter(|t| hyp_teacher.is_some_and(|h| t.speaker.0 == h)),
    );
    let share = |want: &[bool], cond: &dyn Fn(usize) -> bool| {
        let n = want.iter().filter(|x| **x).count();
        let k = (0..frames).filter(|&i| want[i] && cond(i)).count();
        if n == 0 {
            Value::Null
        } else {
            json!(round4(k as f64 / n as f64))
        }
    };
    v["teacher_time_labelled"] = share(&ref_t, &|i| hyp_t[i]);
    let classmate_only: Vec<bool> = (0..frames).map(|i| ref_c[i] && !ref_t[i]).collect();
    v["classmate_time_rejected"] = share(&classmate_only, &|i| !hyp_t[i]);
    Ok(())
}

/// Mirrors the worker's private `DiarCheckpoint` (postcard is positional).
#[derive(serde::Deserialize)]
struct DiarCheckpoint {
    turns: Vec<SpeakerTurn>,
    #[allow(dead_code)]
    own_ms: Vec<(u64, u64)>,
}

fn diarizer_turns(svc: &Service, id: SessionId) -> Result<Option<Vec<SpeakerTurn>>> {
    let jobs = svc.store()?.jobs(id)?;
    let Some(blob) = jobs
        .into_iter()
        .find(|j| j.stage == "diarize")
        .and_then(|j| j.checkpoint)
    else {
        return Ok(None);
    };
    let cp: DiarCheckpoint = postcard::from_bytes(&blob)
        .map_err(|e| DictateError::Internal(format!("diarize checkpoint: {e}")))?;
    Ok(Some(cp.turns))
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}
