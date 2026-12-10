//! End-to-end: record → crash → recover → finalise (in-process and through
//! the real worker binary, including killing the worker mid-job).

use dictate_audio::spool::{SpoolWriter, SyncPolicy};
use dictate_core::{Result, SessionSource, SessionState, Tier, Transition};
use dictate_crypto::Key;
use dictate_store::{JobStatus, Store};
use dictate_worker::paths::AppPaths;
use dictate_worker::pipeline::{self, NullSink};
use dictate_worker::protocol::{read_msg, write_msg, Event, Request, PROTOCOL_VERSION};
use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

/// 2 s "speech" / 1 s pause pattern, mono i16.
fn speechlike(secs: usize) -> Vec<i16> {
    let mut x = Vec::new();
    for s in 0..secs {
        let loud = s % 3 != 2;
        x.extend((0..16_000).map(|i| {
            if loud {
                (((i as f32) * 0.07).sin() * 9000.0) as i16
            } else {
                3
            }
        }));
    }
    x
}

fn setup(
    secs: usize,
    crash: bool,
) -> Result<(tempfile::TempDir, AppPaths, Key, dictate_core::SessionId)> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::new(dir.path());
    paths.ensure()?;
    let master = Key::generate();
    let mut store = Store::open(&paths.db(), master.clone())?;
    let ws = store.create_workspace("Bio 101", "course", &Default::default())?;
    let s = store.create_session(&ws.id, "Untitled lecture", SessionSource::Mic)?;
    store.transition(s.id, Transition::Start, serde_json::json!({}))?;
    let key = store.session_key(s.id)?;
    let mut w = SpoolWriter::create(
        &paths.spool(s.id),
        &key,
        *s.id.0.as_bytes(),
        1,
        16_000,
        SyncPolicy::EveryChunk,
    )?;
    w.write(&speechlike(secs))?;
    if crash {
        drop(w); // app killed: no clean close, session left in Recording
        store.transition(s.id, Transition::CrashDetected, serde_json::json!({}))?;
    } else {
        w.finish()?;
        store.transition(s.id, Transition::Stop, serde_json::json!({}))?;
    }
    Ok((dir, paths, master, s.id))
}

#[test]
fn in_process_finalise_after_crash() -> Result<()> {
    let (_d, paths, master, id) = setup(12, true)?;
    let mut store = Store::open(&paths.db(), master)?;
    assert_eq!(store.sessions_needing_recovery()?.len(), 1);
    let mut engines = dictate_worker::engines::load(&paths, Tier::A, 2, true, false)?;
    pipeline::finalize(&mut store, &paths, &mut engines, id, &mut NullSink)?;

    let row = store.session(id)?;
    assert_eq!(row.state, SessionState::Ready);
    assert!(
        row.duration_ms >= 11_000,
        "recovered audio kept: {}",
        row.duration_ms
    );
    let (_, doc) = store
        .latest_transcript(id)?
        .ok_or_else(|| dictate_core::DictateError::NotFound("t".into()))?;
    assert!(!doc.segments.is_empty());
    let note = store
        .latest_note(id)?
        .ok_or_else(|| dictate_core::DictateError::NotFound("n".into()))?;
    assert_eq!(note.template, "lecture");
    assert!(!paths.spool(id).exists(), "spool removed after transcode");
    assert!(paths.opus(id, 0).exists());
    assert!(paths.clean_opus(id).exists(), "listening copy made");
    let key = store.session_key(id)?;
    let clean = dictate_worker::pipeline::load_clean(&paths, &key, id)?.map(|c| c.len());
    assert!(clean.is_some_and(|n| n > 16_000));
    assert!(store.jobs(id)?.iter().all(|j| j.status == JobStatus::Done));
    assert!(!store.search("review", 10)?.is_empty());

    // Re-run from warm (Opus) storage works too.
    pipeline::reset_stages(&store, id, "asr")?;
    pipeline::finalize(&mut store, &paths, &mut engines, id, &mut NullSink)?;
    assert_eq!(store.session(id)?.state, SessionState::Ready);
    Ok(())
}

fn spawn_worker(
    paths: &AppPaths,
    master: &Key,
) -> Result<(
    std::process::Child,
    BufWriter<std::process::ChildStdin>,
    BufReader<std::process::ChildStdout>,
)> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dictate-worker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut tx = BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| dictate_core::DictateError::Internal("stdin".into()))?,
    );
    let mut rx = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| dictate_core::DictateError::Internal("stdout".into()))?,
    );
    write_msg(
        &mut tx,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            data_dir: paths.root.to_string_lossy().into_owned(),
            master_key_hex: hex::encode(master.as_bytes()),
            tier: Tier::A,
            threads: 1,
            demo_mode: true,
            low_power: false,
        },
    )?;
    assert!(matches!(
        read_msg::<_, Event>(&mut rx)?,
        Some(Event::Ready { .. })
    ));
    Ok((child, tx, rx))
}

#[test]
fn worker_killed_mid_asr_resumes_from_checkpoint() -> Result<()> {
    let (_d, paths, master, id) = setup(60, false)?;

    // First run: kill the worker after a few ASR chunks.
    let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
    write_msg(&mut tx, &Request::Finalize { session_id: id })?;
    let mut seen = 0;
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
            Event::Progress { stage, done, .. } if stage == "asr" && done >= 3 => {
                seen = done;
                break;
            }
            _ => {}
        }
    }
    child.kill()?;
    child.wait()?;
    assert!(seen >= 3);
    {
        let store = Store::open(&paths.db(), master.clone())?;
        let asr = store
            .jobs(id)?
            .into_iter()
            .find(|j| j.stage == "asr")
            .ok_or_else(|| dictate_core::DictateError::NotFound("job".into()))?;
        assert_eq!(asr.status, JobStatus::Running);
        assert!(asr.checkpoint.is_some(), "checkpoint saved before kill");
        assert!(store.integrity_check()?);
    }

    // Second run completes, resuming (first progress event is past chunk 1).
    let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
    write_msg(&mut tx, &Request::Finalize { session_id: id })?;
    let mut first_asr_progress = None;
    let mut ok = false;
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
            Event::Progress { stage, done, .. }
                if stage == "asr" && first_asr_progress.is_none() =>
            {
                first_asr_progress = Some(done)
            }
            Event::Finished { ok: o, .. } => {
                ok = o;
                break;
            }
            _ => {}
        }
    }
    write_msg(&mut tx, &Request::Shutdown)?;
    child.wait()?;
    assert!(ok);
    assert!(
        first_asr_progress.is_some_and(|d| d > seen),
        "resumed at {first_asr_progress:?}, killed after {seen}"
    );
    let store = Store::open(&paths.db(), master)?;
    assert_eq!(store.session(id)?.state, SessionState::Ready);
    Ok(())
}

/// Power policy: the app says "stop" at a stage boundary; the job ends
/// cleanly with finished stages kept, and the next run picks up there.
#[test]
fn worker_stops_at_a_stage_boundary_and_resumes_without_redoing_work() -> Result<()> {
    let (_d, paths, master, id) = setup(20, false)?;
    let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
    write_msg(&mut tx, &Request::Finalize { session_id: id })?;
    let mut asked = Vec::new();
    let mut yielded = false;
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Boundary { next, .. } => {
                let go = next != "align";
                asked.push(next);
                write_msg(&mut tx, &Request::Continue { go })?;
            }
            Event::Finished { yielded: y, ok, .. } => {
                assert!(ok);
                yielded = y;
                break;
            }
            _ => {}
        }
    }
    assert!(yielded);
    assert_eq!(asked, vec!["diarize", "asr", "align"]);
    {
        let store = Store::open(&paths.db(), master.clone())?;
        assert_eq!(store.session(id)?.state, SessionState::Finalizing);
        let jobs = store.jobs(id)?;
        let st = |n: &str| jobs.iter().find(|j| j.stage == n).map(|j| j.status);
        assert_eq!(st("asr"), Some(JobStatus::Done));
        assert_ne!(st("align"), Some(JobStatus::Done));
    }
    // Held while waiting, then resumed: ASR is not run again.
    {
        let mut store = Store::open(&paths.db(), master.clone())?;
        store.transition(id, Transition::Defer, serde_json::json!({}))?;
    }
    write_msg(&mut tx, &Request::Finalize { session_id: id })?;
    let mut asr_skipped = None;
    let mut asked = Vec::new();
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Boundary { next, .. } => {
                asked.push(next);
                write_msg(&mut tx, &Request::Continue { go: true })?;
            }
            Event::StageDone { stage, skipped, .. } if stage == "asr" => {
                asr_skipped = Some(skipped)
            }
            Event::Finished { ok, yielded, .. } => {
                assert!(ok && !yielded);
                break;
            }
            _ => {}
        }
    }
    write_msg(&mut tx, &Request::Shutdown)?;
    child.wait()?;
    assert_eq!(asr_skipped, Some(true));
    assert_eq!(asked, vec!["align", "notes", "transcode"]);
    let store = Store::open(&paths.db(), master)?;
    assert_eq!(store.session(id)?.state, SessionState::Ready);
    // One energy report across both runs, each stage once.
    let report: dictate_worker::energy::EnergyReport = serde_json::from_str(
        &store
            .setting(&format!("energy:{id}"))?
            .ok_or_else(|| dictate_core::DictateError::NotFound("energy".into()))?,
    )
    .map_err(|e| dictate_core::DictateError::Internal(e.to_string()))?;
    let names: Vec<&str> = report.stages.iter().map(|s| s.stage.as_str()).collect();
    assert_eq!(names, vec!["diarize", "asr", "align", "notes", "transcode"]);
    assert!(report.complete);
    assert_eq!(report.asr_hardware, "cpu");
    Ok(())
}

/// The saved transcription checkpoint (postcard bytes), if any.
fn asr_checkpoint(
    paths: &AppPaths,
    master: &Key,
    id: dictate_core::SessionId,
) -> Result<Option<Vec<u8>>> {
    let store = Store::open(&paths.db(), master.clone())?;
    Ok(store
        .jobs(id)?
        .into_iter()
        .find(|j| j.stage == "asr")
        .and_then(|j| j.checkpoint))
}

/// Pause holds a job mid-transcription (no further chunks are written), and
/// resume carries on to the end from the same place.
#[test]
fn worker_pauses_mid_stage_and_resumes_where_it_was() -> Result<()> {
    let (_d, paths, master, id) = setup(60, false)?;
    let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
    write_msg(&mut tx, &Request::Finalize { session_id: id })?;
    let mut paused_at = None;
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
            Event::Progress { stage, done, .. } if stage == "asr" && done >= 2 => {
                write_msg(&mut tx, &Request::Pause)?;
            }
            Event::Paused { session_id } => {
                assert_eq!(session_id, id);
                paused_at = Some(asr_checkpoint(&paths, &master, id)?);
                break;
            }
            Event::Finished { .. } => break,
            _ => {}
        }
    }
    let paused_at =
        paused_at.ok_or_else(|| dictate_core::DictateError::Internal("never paused".into()))?;
    std::thread::sleep(std::time::Duration::from_millis(800));
    assert!(paused_at.is_some());
    assert_eq!(
        asr_checkpoint(&paths, &master, id)?,
        paused_at,
        "no work while paused"
    );
    assert!(child.try_wait()?.is_none(), "still alive while paused");

    write_msg(&mut tx, &Request::Resume)?;
    let (mut resumed, mut ok) = (false, false);
    while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
        match ev {
            Event::Resumed { .. } => resumed = true,
            Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
            Event::Finished { ok: o, yielded, .. } => {
                ok = o && !yielded;
                break;
            }
            _ => {}
        }
    }
    write_msg(&mut tx, &Request::Shutdown)?;
    child.wait()?;
    assert!(resumed && ok);
    let store = Store::open(&paths.db(), master)?;
    assert_eq!(store.session(id)?.state, SessionState::Ready);
    Ok(())
}

fn exits_within(child: &mut std::process::Child, secs: u64) -> Result<bool> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(false)
}

/// The app is force-quit (its end of the pipes closes without a goodbye),
/// whether the job is running or paused: the worker stops at once instead
/// of finishing for nobody, the library stays intact, and the next launch
/// finishes the job from its checkpoint.
#[test]
fn worker_exits_when_the_app_is_force_quit_and_the_job_resumes() -> Result<()> {
    for pause_first in [false, true] {
        let (_d, paths, master, id) = setup(60, false)?;
        let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
        write_msg(&mut tx, &Request::Finalize { session_id: id })?;
        while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
            match ev {
                Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
                Event::Progress { stage, done, .. } if stage == "asr" && done >= 2 => {
                    if !pause_first {
                        break;
                    }
                    write_msg(&mut tx, &Request::Pause)?;
                }
                Event::Paused { .. } => break,
                _ => {}
            }
        }
        // Force quit: the app's pipe ends vanish.
        drop(tx);
        drop(rx);
        assert!(
            exits_within(&mut child, 5)?,
            "worker outlived the app (paused: {pause_first})"
        );
        {
            let store = Store::open(&paths.db(), master.clone())?;
            assert!(store.integrity_check()?);
            assert_eq!(store.session(id)?.state, SessionState::Finalizing);
        }
        assert!(asr_checkpoint(&paths, &master, id)?.is_some());

        // Next launch.
        let (mut child, mut tx, mut rx) = spawn_worker(&paths, &master)?;
        write_msg(&mut tx, &Request::Finalize { session_id: id })?;
        let mut ok = false;
        while let Some(ev) = read_msg::<_, Event>(&mut rx)? {
            match ev {
                Event::Boundary { .. } => write_msg(&mut tx, &Request::Continue { go: true })?,
                Event::Finished { ok: o, .. } => {
                    ok = o;
                    break;
                }
                _ => {}
            }
        }
        write_msg(&mut tx, &Request::Shutdown)?;
        child.wait()?;
        assert!(ok);
        let store = Store::open(&paths.db(), master)?;
        assert_eq!(store.session(id)?.state, SessionState::Ready);
    }
    Ok(())
}

fn supervisor(paths: &AppPaths, master: &Key) -> dictate_worker::supervisor::Supervisor {
    dictate_worker::supervisor::Supervisor::new(dictate_worker::supervisor::WorkerConfig {
        exe: env!("CARGO_BIN_EXE_dictate-worker").into(),
        data_dir: paths.root.clone(),
        master_key_hex: hex::encode(master.as_bytes()),
        tier: Tier::A,
        threads: 1,
        low_power_threads: 1,
        demo_mode: true,
        profile: dictate_core::Profile::Efficient,
    })
}

/// "Process later" on a running job stops it at once (not at the end of the
/// step), without counting as a crash; the next run finishes it.
#[test]
fn supervisor_stops_a_running_job_at_once_and_pauses_across_jobs() -> Result<()> {
    use dictate_worker::supervisor::JobEnd;
    let (_d, paths, master, id) = setup(60, false)?;
    let mut sup = supervisor(&paths, &master);
    let handle = sup.handle();
    let mut stopped_at = 0;
    let end = sup.finalize(
        id,
        |e| {
            if let Event::Progress { stage, done, .. } = e {
                if stage == "asr" && *done >= 2 && stopped_at == 0 {
                    stopped_at = *done;
                    handle.stop_job();
                }
            }
        },
        |_| true,
    )?;
    assert_eq!(end, JobEnd::Yielded);
    assert!(stopped_at >= 2);
    {
        let store = Store::open(&paths.db(), master.clone())?;
        assert_eq!(store.session(id)?.state, SessionState::Finalizing);
    }

    // Paused before the job starts: a new worker starts paused and holds.
    handle.pause();
    let h2 = handle.clone();
    let resumer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(800));
        h2.resume();
    });
    let t0 = std::time::Instant::now();
    let mut paused_seen = false;
    let end = sup.finalize(
        id,
        |e| {
            if matches!(e, Event::Paused { .. }) {
                paused_seen = true;
            }
        },
        |_| true,
    )?;
    let _ = resumer.join();
    assert_eq!(end, JobEnd::Done { ok: true });
    assert!(paused_seen, "the job reported that it was paused");
    assert!(t0.elapsed() >= std::time::Duration::from_millis(700));
    sup.shutdown();
    let store = Store::open(&paths.db(), master)?;
    assert_eq!(store.session(id)?.state, SessionState::Ready);
    Ok(())
}
