//! Serial finalisation queue (SPEC §3.1, §5.6). One background thread owns
//! the worker supervisor; sessions are finalised one at a time, in order.
//! Duplicate requests for a queued session are ignored.

use dictate_core::SessionId;
use dictate_worker::protocol::Event;
use dictate_worker::supervisor::{Supervisor, WorkerConfig};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueEvent {
    Queued {
        session_id: SessionId,
        position: usize,
    },
    Started {
        session_id: SessionId,
    },
    Worker {
        event: Event,
    },
    /// The worker could not be (re)started or kept crashing.
    Failed {
        session_id: SessionId,
        code: String,
        message: String,
    },
}

enum Cmd {
    Run(SessionId),
    Stop,
}

pub struct FinalizeQueue {
    tx: Sender<Cmd>,
    pending: Arc<Mutex<HashSet<SessionId>>>,
    handle: Option<JoinHandle<()>>,
}

impl FinalizeQueue {
    pub fn spawn(cfg: WorkerConfig, on_event: impl Fn(QueueEvent) + Send + Sync + 'static) -> Self {
        let (tx, rx) = channel::<Cmd>();
        let pending = Arc::new(Mutex::new(HashSet::new()));
        let p = pending.clone();
        let on_event = Arc::new(on_event);
        let handle = std::thread::Builder::new()
            .name("finalize-queue".into())
            .spawn(move || {
                let mut sup = Supervisor::new(cfg);
                while let Ok(Cmd::Run(id)) = rx.recv() {
                    on_event(QueueEvent::Started { session_id: id });
                    let ev = on_event.clone();
                    let res =
                        sup.finalize(id, move |e| ev(QueueEvent::Worker { event: e.clone() }));
                    if let Err(e) = res {
                        on_event(QueueEvent::Failed {
                            session_id: id,
                            code: e.code().to_string(),
                            message: e.user_action().to_string(),
                        });
                    }
                    if let Ok(mut g) = p.lock() {
                        g.remove(&id);
                    }
                }
                sup.shutdown();
            })
            .ok();
        Self {
            tx,
            pending,
            handle,
        }
    }

    /// Returns false if the session was already queued.
    pub fn enqueue(&self, id: SessionId) -> bool {
        let Ok(mut g) = self.pending.lock() else {
            return false;
        };
        if !g.insert(id) {
            return false;
        }
        self.tx.send(Cmd::Run(id)).is_ok()
    }

    pub fn len(&self) -> usize {
        self.pending.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for FinalizeQueue {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        // Do not block app exit on a long job: the worker is killed with the
        // supervisor and the job resumes from its checkpoint next launch.
        if let Some(h) = self.handle.take() {
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}
