//! Spawns and supervises the worker process (SPEC §3.1): restarts it with
//! exponential back-off (1, 2, 4, 8, 16 s; max 5 tries per job) and resumes
//! the job, which continues from its checkpoint.

use crate::protocol::{read_msg, write_msg, Event, Request, PROTOCOL_VERSION};
use dictate_core::{DictateError, Profile, Result, SessionId, Tier};
use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct WorkerConfig {
    pub exe: PathBuf,
    pub data_dir: PathBuf,
    pub master_key_hex: String,
    pub tier: Tier,
    /// Threads in the efficient profile.
    pub threads: usize,
    /// Threads in the low-power profile.
    pub low_power_threads: usize,
    pub demo_mode: bool,
    /// The profile the next worker starts with (see [`Supervisor::set_profile`]).
    pub profile: Profile,
}

/// How a job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Done {
        ok: bool,
    },
    /// Stopped at a stage boundary because `may_continue` said no.
    Yielded,
}

struct Running {
    stdout: BufReader<ChildStdout>,
}

/// The worker's stdin and process, shared with [`SupervisorHandle`] so
/// another thread can pause, resume or stop a job while this one waits for
/// the worker's events.
#[derive(Default)]
struct Link {
    stdin: Option<BufWriter<ChildStdin>>,
    child: Option<Child>,
}

#[derive(Default)]
struct Shared {
    link: Mutex<Link>,
    /// Processing is paused; a restarted worker is paused again at once.
    paused: AtomicBool,
    /// The running job was stopped on purpose ([`SupervisorHandle::stop_job`]).
    stopped: AtomicBool,
}

impl Shared {
    fn write(&self, req: &Request) -> Result<()> {
        let mut g = self
            .link
            .lock()
            .map_err(|_| DictateError::Internal("worker link poisoned".into()))?;
        let stdin = g
            .stdin
            .as_mut()
            .ok_or_else(|| DictateError::Internal("worker not running".into()))?;
        write_msg(stdin, req)
    }
}

/// Controls the worker from any thread.
#[derive(Clone)]
pub struct SupervisorHandle(Arc<Shared>);

impl SupervisorHandle {
    /// Pause processing: the running job holds at its next pause point
    /// (several times a second while transcribing; some steps, such as
    /// speaker detection, only pause when they finish), with its models
    /// loaded. Later jobs wait too, until [`SupervisorHandle::resume`].
    pub fn pause(&self) {
        self.0.paused.store(true, Ordering::SeqCst);
        let _ = self.0.write(&Request::Pause);
    }

    pub fn resume(&self) {
        self.0.paused.store(false, Ordering::SeqCst);
        let _ = self.0.write(&Request::Resume);
    }

    pub fn is_paused(&self) -> bool {
        self.0.paused.load(Ordering::SeqCst)
    }

    /// Stop the running job now, mid-stage. The worker is ended; finished
    /// stages and the transcription checkpoint (saved every chunk) are
    /// kept, and the job resumes from them next time. The supervisor's
    /// `finalize` returns [`JobEnd::Yielded`].
    pub fn stop_job(&self) {
        if let Ok(mut g) = self.0.link.lock() {
            if let Some(child) = g.child.as_mut() {
                self.0.stopped.store(true, Ordering::SeqCst);
                let _ = child.kill();
            }
        }
    }
}

pub struct Supervisor {
    cfg: WorkerConfig,
    running: Option<Running>,
    shared: Arc<Shared>,
    pub max_attempts: u32,
}

impl Supervisor {
    pub fn new(cfg: WorkerConfig) -> Self {
        Self {
            cfg,
            running: None,
            shared: Arc::new(Shared::default()),
            max_attempts: 5,
        }
    }

    pub fn handle(&self) -> SupervisorHandle {
        SupervisorHandle(self.shared.clone())
    }

    pub fn profile(&self) -> Profile {
        self.cfg.profile
    }

    /// Use `profile` for the next job. Threads and priority are fixed when
    /// the worker starts, so a running worker with another profile is shut
    /// down (between jobs) and the next job starts a new one.
    pub fn set_profile(&mut self, profile: Profile) {
        if profile != self.cfg.profile {
            self.shutdown();
            self.cfg.profile = profile;
        }
    }

    fn spawn(&mut self) -> Result<()> {
        let mut cmd = worker_command(&self.cfg.exe, self.cfg.profile);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
        let mut stdin = BufWriter::new(stdin);
        let mut r = Running {
            stdout: BufReader::new(stdout),
        };
        write_msg(
            &mut stdin,
            &Request::Hello {
                protocol: PROTOCOL_VERSION,
                data_dir: self.cfg.data_dir.to_string_lossy().into_owned(),
                master_key_hex: self.cfg.master_key_hex.clone(),
                tier: self.cfg.tier,
                threads: match self.cfg.profile {
                    Profile::Efficient => self.cfg.threads,
                    Profile::LowPower => self.cfg.low_power_threads,
                },
                demo_mode: self.cfg.demo_mode,
                low_power: self.cfg.profile == Profile::LowPower,
            },
        )?;
        match read_msg::<_, Event>(&mut r.stdout) {
            Ok(Some(Event::Ready { .. })) => {}
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(DictateError::Internal(format!(
                    "worker did not start: {other:?}"
                )));
            }
        }
        if let Ok(mut g) = self.shared.link.lock() {
            g.stdin = Some(stdin);
            g.child = Some(child);
        }
        self.running = Some(r);
        // Paused while no worker ran (or it was restarted): pause this one.
        if self.shared.paused.load(Ordering::SeqCst) {
            self.shared.write(&Request::Pause)?;
        }
        Ok(())
    }

    /// Finalise a session, restarting the worker on crashes. `on_event`
    /// receives progress events; `may_continue(next_stage)` is asked at
    /// every stage boundary.
    pub fn finalize(
        &mut self,
        id: SessionId,
        mut on_event: impl FnMut(&Event),
        mut may_continue: impl FnMut(&str) -> bool,
    ) -> Result<JobEnd> {
        let mut attempt = 0u32;
        self.shared.stopped.store(false, Ordering::SeqCst);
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
            let outcome = self.run_job(id, &mut on_event, &mut may_continue);
            if self.shared.stopped.swap(false, Ordering::SeqCst) {
                // Stopped on purpose: not a crash, and not retried.
                self.kill();
                return Ok(JobEnd::Yielded);
            }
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

    fn run_job(
        &mut self,
        id: SessionId,
        on_event: &mut impl FnMut(&Event),
        may_continue: &mut impl FnMut(&str) -> bool,
    ) -> Result<JobEnd> {
        let shared = self.shared.clone();
        let r = self
            .running
            .as_mut()
            .ok_or_else(|| DictateError::Internal("worker not running".into()))?;
        shared.write(&Request::Finalize { session_id: id })?;
        loop {
            match read_msg::<_, Event>(&mut r.stdout)? {
                None => return Err(DictateError::Internal("worker exited".into())),
                Some(Event::Boundary { session_id, next }) if session_id == id => {
                    let go = may_continue(&next);
                    shared.write(&Request::Continue { go })?;
                }
                Some(Event::Finished {
                    session_id,
                    ok,
                    yielded,
                    ..
                }) if session_id == id => {
                    if yielded {
                        return Ok(JobEnd::Yielded);
                    }
                    on_event(&Event::Finished {
                        session_id,
                        ok,
                        error_code: None,
                        yielded: false,
                    });
                    return Ok(JobEnd::Done { ok });
                }
                Some(ev) => on_event(&ev),
            }
        }
    }

    fn take_link(&self) -> (Option<BufWriter<ChildStdin>>, Option<Child>) {
        match self.shared.link.lock() {
            Ok(mut g) => (g.stdin.take(), g.child.take()),
            Err(_) => (None, None),
        }
    }

    pub fn kill(&mut self) {
        self.running = None;
        let (_stdin, child) = self.take_link();
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn shutdown(&mut self) {
        if self.running.is_none() {
            return;
        }
        if self.shared.paused.load(Ordering::SeqCst) {
            // A paused job does not read requests; checkpoints are saved.
            self.kill();
            return;
        }
        let _ = self.shared.write(&Request::Shutdown);
        self.running = None;
        let (stdin, child) = self.take_link();
        drop(stdin);
        if let Some(mut c) = child {
            let _ = c.wait();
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

/// The worker command for `profile`. It runs below normal priority so
/// capture and the UI stay responsive (SPEC §12.2); in the low-power
/// profile, on a Mac, under background QoS, which confines it (and the
/// helpers it starts) to the efficiency cores.
fn worker_command(exe: &std::path::Path, profile: Profile) -> Command {
    #[cfg(target_os = "macos")]
    {
        let taskpolicy = std::path::Path::new("/usr/sbin/taskpolicy");
        if profile == Profile::LowPower && taskpolicy.exists() {
            let mut c = Command::new(taskpolicy);
            c.arg("-b").arg(exe);
            return c;
        }
    }
    #[cfg(unix)]
    {
        let nice = std::path::Path::new("/usr/bin/nice");
        if nice.exists() {
            let level = if profile == Profile::LowPower {
                "19"
            } else {
                "10"
            };
            let mut c = Command::new(nice);
            c.arg("-n").arg(level).arg(exe);
            return c;
        }
        Command::new(exe)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
        let mut c = Command::new(exe);
        c.creation_flags(if profile == Profile::LowPower {
            IDLE_PRIORITY_CLASS
        } else {
            BELOW_NORMAL_PRIORITY_CLASS
        });
        c
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = profile;
        Command::new(exe)
    }
}
