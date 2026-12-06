//! `dictate-worker` binary. Spawned by the app's supervisor; speaks the
//! length-prefixed JSON protocol in [`dictate_worker::protocol`] on stdio.

use dictate_core::{DictateError, Result, SessionId};
use dictate_crypto::Key;
use dictate_store::Store;
use dictate_worker::engines;
use dictate_worker::paths::AppPaths;
use dictate_worker::pipeline::{self, ProgressSink};
use dictate_worker::protocol::{read_msg, write_msg, Event, Request, PROTOCOL_VERSION};
use std::io::{BufReader, BufWriter, Stdout, Write};

struct Sink<'a> {
    out: &'a mut BufWriter<Stdout>,
    id: SessionId,
}

impl ProgressSink for Sink<'_> {
    fn progress(&mut self, stage: &str, done: usize, total: usize) {
        let _ = write_msg(
            self.out,
            &Event::Progress {
                session_id: self.id,
                stage: stage.into(),
                done,
                total,
            },
        );
    }
    fn stage_done(&mut self, stage: &str, skipped: bool, note: Option<String>) {
        let _ = write_msg(
            self.out,
            &Event::StageDone {
                session_id: self.id,
                stage: stage.into(),
                skipped,
                note,
            },
        );
    }
}

fn key_from_hex(h: &str) -> Result<Key> {
    let b = hex::decode(h).map_err(|_| DictateError::Crypto("bad key".into()))?;
    let arr: [u8; 32] = b
        .try_into()
        .map_err(|_| DictateError::Crypto("bad key length".into()))?;
    Ok(Key::from_bytes(arr))
}

fn run() -> Result<()> {
    let stdin = std::io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let mut out = BufWriter::new(std::io::stdout());

    let Some(Request::Hello {
        protocol,
        data_dir,
        master_key_hex,
        tier,
        threads,
        demo_mode,
    }) = read_msg(&mut input)?
    else {
        return Err(DictateError::Internal("expected hello".into()));
    };
    if protocol != PROTOCOL_VERSION {
        write_msg(
            &mut out,
            &Event::Error {
                code: "E-IPC-001".into(),
                message: "protocol mismatch".into(),
            },
        )?;
        return Ok(());
    }
    let paths = AppPaths::new(data_dir);
    paths.ensure()?;
    // Logs go to a file (stdout is the IPC channel). No user content is logged.
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.logs_dir().join("worker.log"))
    {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .try_init();
    }
    let mut store = Store::open(&paths.db(), key_from_hex(&master_key_hex)?)?;
    let mut engines = None;
    write_msg(
        &mut out,
        &Event::Ready {
            protocol: PROTOCOL_VERSION,
        },
    )?;

    while let Some(req) = read_msg::<_, Request>(&mut input)? {
        match req {
            Request::Ping => write_msg(&mut out, &Event::Pong)?,
            Request::Shutdown => break,
            Request::Hello { .. } => {}
            Request::Finalize { session_id } => {
                if engines.is_none() {
                    match engines::load(&paths, tier, threads, demo_mode) {
                        Ok(e) => {
                            tracing::info!(loaded = ?e.summary, "engines loaded");
                            engines = Some(e);
                        }
                        Err(e) => {
                            tracing::error!(code = %e.code(), error = %e, "could not load models");
                            pipeline::mark_failed(&mut store, session_id, &e);
                            write_msg(
                                &mut out,
                                &Event::Finished {
                                    session_id,
                                    ok: false,
                                    error_code: Some(e.code().to_string()),
                                },
                            )?;
                            continue;
                        }
                    }
                }
                let Some(eng) = engines.as_mut() else {
                    continue;
                };
                let mut sink = Sink {
                    out: &mut out,
                    id: session_id,
                };
                let r = pipeline::finalize(&mut store, &paths, eng, session_id, &mut sink);
                write_msg(
                    &mut out,
                    &Event::Finished {
                        session_id,
                        ok: r.is_ok(),
                        error_code: r.err().map(|e| e.code().to_string()),
                    },
                )?;
            }
        }
        out.flush()?;
    }
    Ok(())
}

/// `dictate-worker --check-models <data_dir> [A|B|C]`: load the installed
/// models and print what would be used (diagnostics; no user data read).
fn check_models(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .ok_or_else(|| DictateError::Internal("usage: --check-models <data_dir> [tier]".into()))?;
    let tier = match args.get(1).map(String::as_str) {
        Some("B") => dictate_core::Tier::B,
        Some("C") => dictate_core::Tier::C,
        _ => dictate_core::Tier::A,
    };
    let paths = AppPaths::new(dir);
    for m in engines::installed(&paths) {
        println!(
            "installed: {} ({:?}, {})",
            m.entry.id, m.entry.role, m.entry.kind
        );
    }
    let e = engines::load(&paths, tier, 2, false)?;
    for line in e.summary {
        println!("{line}");
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--check-models") {
        if let Err(e) = check_models(&args[1..]) {
            eprintln!("dictate-worker: {} ({})", e.code(), e);
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = run() {
        eprintln!("dictate-worker: {} ({})", e.code(), e);
        std::process::exit(1);
    }
}
