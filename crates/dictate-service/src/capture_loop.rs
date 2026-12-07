//! Capture thread: opens the device(s) with cpal, drains the lock-free ring
//! buffers every 50 ms into the [`Recorder`], and obeys pause/mark/stop.
//! cpal streams are not `Send` on every platform, so they are opened and
//! dropped on this thread.

use crate::live::LiveMsg;
use crate::recorder::{Recorder, RecorderStatus, TICK};
use crate::service::Service;
use dictate_audio::{capture, dsp};
use dictate_core::{DictateError, Result, SessionId, SessionSource};
use std::sync::mpsc::{channel, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

pub use dictate_audio::capture::{
    list_devices, system_audio_support, DeviceInfo, SystemAudioSupport,
};

pub enum Ctl {
    Pause,
    Resume,
    Mark(String, Sender<Result<u64>>),
    Stop(Sender<Result<SessionId>>),
}

pub struct RecordingHandle {
    pub id: SessionId,
    tx: Sender<Ctl>,
}

pub struct Sources {
    /// Microphone device name; `Some(None)` = default input.
    pub mic: Option<Option<String>>,
    /// System-audio device (loopback / monitor source).
    pub system: Option<String>,
}

impl RecordingHandle {
    pub fn pause(&self) {
        let _ = self.tx.send(Ctl::Pause);
    }
    pub fn resume(&self) {
        let _ = self.tx.send(Ctl::Resume);
    }
    pub fn mark(&self, label: &str) -> Result<u64> {
        let (tx, rx) = channel();
        self.tx
            .send(Ctl::Mark(label.into(), tx))
            .map_err(|_| DictateError::Device("recording ended".into()))?;
        rx.recv()
            .map_err(|_| DictateError::Device("recording ended".into()))?
    }
    /// Stop and close the spool; returns the session to finalise.
    pub fn stop(self) -> Result<SessionId> {
        let (tx, rx) = channel();
        self.tx
            .send(Ctl::Stop(tx))
            .map_err(|_| DictateError::Device("recording ended".into()))?;
        rx.recv()
            .map_err(|_| DictateError::Device("recording ended".into()))?
    }
}

/// Start recording on a dedicated thread. `on_status` is called ~4×/s;
/// `on_ended` is called if the recording stops by itself (disk full).
pub fn start(
    svc: Arc<Service>,
    workspace_id: String,
    title: String,
    sources: Sources,
    live: Option<SyncSender<LiveMsg>>,
    on_status: impl Fn(&RecorderStatus) + Send + 'static,
    on_ended: impl FnOnce(Result<SessionId>) + Send + 'static,
) -> Result<RecordingHandle> {
    let (ready_tx, ready_rx) = channel::<Result<SessionId>>();
    let (ctl_tx, ctl_rx) = channel::<Ctl>();
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let setup = (|| -> Result<(Vec<capture::Capture>, Recorder)> {
                let mut caps = Vec::new();
                if let Some(mic) = &sources.mic {
                    caps.push(capture::open(mic.as_deref())?);
                }
                if let Some(sys) = &sources.system {
                    caps.push(capture::open(Some(sys))?);
                }
                let source = match (sources.mic.is_some(), sources.system.is_some()) {
                    (true, true) => SessionSource::Both,
                    (false, true) => SessionSource::System,
                    (true, false) => SessionSource::Mic,
                    (false, false) => {
                        return Err(DictateError::Device(
                            "choose a microphone or system audio".into(),
                        ))
                    }
                };
                let rates: Vec<u32> = caps.iter().map(|c| c.sample_rate).collect();
                let mut rec = Recorder::start(&svc, &workspace_id, &title, source, &rates)?;
                if let Some(l) = live {
                    rec.set_live(l);
                }
                Ok((caps, rec))
            })();
            let (caps, rec) = match setup {
                Ok(x) => x,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(rec.id));
            run(&svc, caps, rec, &ctl_rx, &on_status, on_ended);
        })
        .map_err(|e| DictateError::Internal(e.to_string()))?;
    let id = ready_rx
        .recv()
        .map_err(|_| DictateError::Internal("capture thread exited".into()))??;
    Ok(RecordingHandle { id, tx: ctl_tx })
}

fn run(
    svc: &Service,
    mut caps: Vec<capture::Capture>,
    mut rec: Recorder,
    ctl: &Receiver<Ctl>,
    on_status: &dyn Fn(&RecorderStatus),
    on_ended: impl FnOnce(Result<SessionId>),
) {
    let mut buf = Vec::new();
    let mut last_status = Instant::now();
    loop {
        for (i, c) in caps.iter_mut().enumerate() {
            buf.clear();
            c.drain(&mut buf);
            if buf.is_empty() {
                continue;
            }
            let mono = dsp::downmix(&buf, usize::from(c.channels));
            if let Err(e) = rec.push(i, &mono) {
                tracing::error!(code = %e.code(), "spool write failed; stopping");
                drop(caps);
                on_ended(rec.stop(svc));
                return;
            }
        }
        if rec.must_stop() {
            drop(caps);
            on_ended(rec.stop(svc));
            return;
        }
        if last_status.elapsed() >= TICK * 5 {
            on_status(&rec.status());
            last_status = Instant::now();
        }
        match ctl.try_recv() {
            Ok(Ctl::Pause) => {
                if let Err(e) = rec.pause(svc) {
                    tracing::warn!(code = %e.code(), "pause failed");
                }
            }
            Ok(Ctl::Resume) => {
                // Discard audio captured while paused.
                for c in &mut caps {
                    buf.clear();
                    c.drain(&mut buf);
                }
                if let Err(e) = rec.resume(svc) {
                    tracing::warn!(code = %e.code(), "resume failed");
                }
            }
            Ok(Ctl::Mark(label, reply)) => {
                let _ = reply.send(rec.mark(svc, &label));
            }
            Ok(Ctl::Stop(reply)) => {
                drop(caps);
                let _ = reply.send(rec.stop(svc));
                return;
            }
            Err(TryRecvError::Disconnected) => {
                drop(caps);
                on_ended(rec.stop(svc));
                return;
            }
            Err(TryRecvError::Empty) => {}
        }
        std::thread::sleep(TICK);
    }
}
