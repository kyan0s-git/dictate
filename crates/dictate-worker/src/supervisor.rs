//! Spawns and supervises the worker process (SPEC §3.1): restarts it with
//! exponential back-off (1, 2, 4, 8, 16 s; max 5 tries per job) and resumes
//! the job, which continues from its checkpoint.

use crate::protocol::{read_msg, write_msg, Event, Request, PROTOCOL_VERSION};
use dictate_core::{DictateError, Result, SessionId, Tier};
use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

pub struct WorkerConfig {
    pub exe: PathBuf,
    pub data_dir: PathBuf,
    pub master_key_hex: String,
    pub tier: Tier,
    pub threads: usize,
    pub demo_mode: bool,
}

struct Running {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

pub struct Supervisor {
    cfg: WorkerConfig,
    running: Option<Running>,
    pub max_attempts: u32,
}

impl Supervisor {
    pub fn new(cfg: WorkerConfig) -> Self {
        Self {
            cfg,
            running: None,
            max_attempts: 5,
        }
    }

    fn spawn(&mut self) -> Result<()> {
        let mut cmd = Command::new(&self.cfg.exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        lower_priority(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| DictateError::Internal(format!("spawn worker: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DictateError::Internal("worker stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DictateError::Internal("worker stdout".into()))?;
        let mut r = Running {
            child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
        };
        write_msg(
            &mut r.stdin,
            &Request::Hello {
                protocol: PROTOCOL_VERSION,
                data_dir: self.cfg.data_dir.to_string_lossy().into_owned(),
                master_key_hex: self.cfg.master_key_hex.clone(),
                tier: self.cfg.tier,
                threads: self.cfg.threads,
                demo_mode: self.cfg.demo_mode,
            },
        )?;
        match read_msg::<_, Event>(&mut r.stdout)? {
            Some(Event::Ready { .. }) => {}
            other => {
                return Err(DictateError::Internal(format!(
                    "worker did not start: {other:?}"
                )))
            }
        }
        self.running = Some(r);
        Ok(())
    }

    /// Finalise a session, restarting the worker on crashes. `on_event`
    /// receives progress events.
    pub fn finalize(&mut self, id: SessionId, mut on_event: impl FnMut(&Event)) -> Result<bool> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            if self.running.is_none() {
                if let Err(e) = self.spawn() {
                    if attempt >= self.max_attempts {
                        return Err(e);
                    }
                    std::thread::sleep(backoff(attempt));
                    continue;
                }
            }
            let outcome = self.run_job(id, &mut on_event);
            match outcome {
                Ok(ok) => return Ok(ok),
                Err(e) => {
                    tracing::warn!(attempt, code = %e.code(), "worker crashed during job; restarting");
                    self.kill();
                    if attempt >= self.max_attempts {
                        return Err(DictateError::Internal("worker kept crashing".into()));
                    }
                    std::thread::sleep(backoff(attempt));
                }
            }
        }
    }

    fn run_job(&mut self, id: SessionId, on_event: &mut impl FnMut(&Event)) -> Result<bool> {
        let r = self
            .running
            .as_mut()
            .ok_or_else(|| DictateError::Internal("worker not running".into()))?;
        write_msg(&mut r.stdin, &Request::Finalize { session_id: id })?;
        loop {
            match read_msg::<_, Event>(&mut r.stdout)? {
                None => return Err(DictateError::Internal("worker exited".into())),
                Some(Event::Finished { session_id, ok, .. }) if session_id == id => {
                    on_event(&Event::Finished {
                        session_id,
                        ok,
                        error_code: None,
                    });
                    return Ok(ok);
                }
                Some(ev) => on_event(&ev),
            }
        }
    }

    pub fn kill(&mut self) {
        if let Some(mut r) = self.running.take() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(r) = self.running.as_mut() {
            let _ = write_msg(&mut r.stdin, &Request::Shutdown);
        }
        if let Some(mut r) = self.running.take() {
            let _ = r.child.wait();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.saturating_sub(1).min(4))
}

#[cfg(unix)]
fn lower_priority(cmd: &mut Command) {
    // `nice` the worker so capture and UI stay responsive (SPEC §12.2).
    let exe = cmd.get_program().to_owned();
    let args: Vec<_> = cmd.get_args().map(|a| a.to_owned()).collect();
    if std::path::Path::new("/usr/bin/nice").exists() {
        *cmd = Command::new("/usr/bin/nice");
        cmd.arg("-n").arg("10").arg(exe).args(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
    }
}

#[cfg(not(unix))]
fn lower_priority(_cmd: &mut Command) {}
