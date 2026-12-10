//! Serial finalisation queue (SPEC §3.1, §5.6) under the power policy
//! (design: power-efficient processing §1). One background thread owns the
//! worker supervisor; sessions are finalised one at a time, in order.
//!
//! Before each job, and at every stage boundary inside one, the queue asks
//! [`power::decide`] what to do. A session it may not run now is held in
//! the `waiting` state (reason "power" or, when the user chose "Process
//! later", "later") and starts when that changes or when the user presses
//! "Process now". A profile change restarts the worker at the next stage
//! boundary; finished stages are checkpointed, so nothing is redone.
//!
//! Processing can also be paused as a whole ([`FinalizeQueue::pause`]):
//! the running job holds mid-stage with its models loaded, nothing new
//! starts, and the choice survives a restart.

use crate::power::{self, BatterySetting, Decision, PowerStatus};
use dictate_core::{Profile, SessionId};
use dictate_worker::protocol::Event;
use dictate_worker::supervisor::{JobEnd, Supervisor, SupervisorHandle, WorkerConfig};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// How often the power source is re-read while sessions wait.
pub const POWER_POLL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// On battery with "Wait until plugged in".
    Power,
    /// The user chose "Process later".
    Later,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::Later => "later",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "power" => Some(Self::Power),
            "later" => Some(Self::Later),
            _ => None,
        }
    }
}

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
    /// The session waits (see [`WaitReason`]).
    Held {
        session_id: SessionId,
        reason: WaitReason,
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

/// What the queue needs from the app: the power source, the setting, and
/// a place to record waiting sessions. [`crate::Service`] implements it.
pub trait QueueHost: Send + Sync + 'static {
    fn power(&self) -> PowerStatus {
        power::read()
    }
    fn battery_setting(&self) -> BatterySetting;
    /// A persisted "Process later" choice.
    fn wait_reason(&self, id: SessionId) -> Option<WaitReason>;
    /// Move the session to `waiting`. Returns true if that changed anything.
    fn hold(&self, id: SessionId, reason: WaitReason) -> bool;
    /// Forget why the session waited (it is about to run).
    fn release(&self, id: SessionId);
    /// Processing was paused (persisted, so it survives a restart).
    fn paused(&self) -> bool {
        false
    }
    fn set_paused(&self, _paused: bool) {}
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    /// "Process now": runs whatever the power policy says.
    pub forced: bool,
    /// "Process later": held until "Process now".
    pub later: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Run(Profile),
    Hold(WaitReason),
}

/// What to do with one queued session now.
pub fn classify(flags: Flags, decision: Decision) -> Action {
    if flags.later && !flags.forced {
        return Action::Hold(WaitReason::Later);
    }
    match (decision, flags.forced) {
        (Decision::Run(p), _) => Action::Run(p),
        // "Process now" on battery with "wait": full speed, it was asked for.
        (Decision::Wait, true) => Action::Run(Profile::Efficient),
        (Decision::Wait, false) => Action::Hold(WaitReason::Power),
    }
}

#[derive(Default)]
struct Shared {
    order: Vec<SessionId>,
    flags: HashMap<SessionId, Flags>,
    running: Option<SessionId>,
    /// Processing is paused: nothing new starts.
    paused: bool,
}

enum Cmd {
    Wake,
    Stop,
}

pub struct FinalizeQueue {
    tx: Sender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    host: Arc<dyn QueueHost>,
    worker: SupervisorHandle,
    handle: Option<JoinHandle<()>>,
}

impl FinalizeQueue {
    pub fn spawn(
        cfg: WorkerConfig,
        host: Arc<dyn QueueHost>,
        on_event: impl Fn(QueueEvent) + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = channel::<Cmd>();
        let paused = host.paused();
        let shared = Arc::new(Mutex::new(Shared {
            paused,
            ..Shared::default()
        }));
        let sh = shared.clone();
        let h = host.clone();
        let mut sup = Supervisor::new(cfg);
        let worker = sup.handle();
        if paused {
            worker.pause();
        }
        let handle = std::thread::Builder::new()
            .name("finalize-queue".into())
            .spawn(move || {
                loop {
                    let next = plan(&sh, h.as_ref(), &on_event);
                    let Some((id, profile)) = next else {
                        match rx.recv_timeout(POWER_POLL) {
                            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                            Ok(Cmd::Wake) | Err(RecvTimeoutError::Timeout) => continue,
                        }
                    };
                    if matches!(rx.try_recv(), Ok(Cmd::Stop)) {
                        break;
                    }
                    h.release(id);
                    sup.set_profile(profile);
                    on_event(QueueEvent::Started { session_id: id });
                    let res = sup.finalize(
                        id,
                        |e| on_event(QueueEvent::Worker { event: e.clone() }),
                        |_next| {
                            let decision = power::decide(h.battery_setting(), &h.power());
                            let flags = flags_of(&sh, id);
                            classify(flags, decision) == Action::Run(profile)
                        },
                    );
                    let done = match res {
                        Ok(JobEnd::Yielded) => false,
                        Ok(JobEnd::Done { .. }) => true,
                        Err(e) => {
                            on_event(QueueEvent::Failed {
                                session_id: id,
                                code: e.code().to_string(),
                                message: e.user_action().to_string(),
                            });
                            true
                        }
                    };
                    if let Ok(mut g) = sh.lock() {
                        g.running = None;
                        if done {
                            g.order.retain(|x| *x != id);
                            g.flags.remove(&id);
                        }
                    }
                }
                sup.shutdown();
            })
            .ok();
        Self {
            tx,
            shared,
            host,
            worker,
            handle,
        }
    }

    /// Pause all processing: the running job holds where it is (models
    /// loaded, nothing lost) and nothing new starts until [`Self::resume`].
    /// Remembered across restarts.
    pub fn pause(&self) {
        if let Ok(mut g) = self.shared.lock() {
            g.paused = true;
        }
        self.host.set_paused(true);
        self.worker.pause();
    }

    pub fn resume(&self) {
        if let Ok(mut g) = self.shared.lock() {
            g.paused = false;
        }
        self.host.set_paused(false);
        self.worker.resume();
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.lock().map(|g| g.paused).unwrap_or(false)
    }

    /// The session being processed now, if any.
    pub fn running(&self) -> Option<SessionId> {
        self.shared.lock().ok().and_then(|g| g.running)
    }

    /// Returns false if the session was already queued.
    pub fn enqueue(&self, id: SessionId) -> bool {
        let later = self.host.wait_reason(id) == Some(WaitReason::Later);
        let Ok(mut g) = self.shared.lock() else {
            return false;
        };
        if g.order.contains(&id) {
            return false;
        }
        g.order.push(id);
        g.flags.insert(
            id,
            Flags {
                forced: false,
                later,
            },
        );
        drop(g);
        self.tx.send(Cmd::Wake).is_ok()
    }

    /// "Process now": run this session as soon as the worker is free,
    /// whatever the power policy says, and never pause it for power.
    pub fn process_now(&self, id: SessionId) {
        // Asking for it now also ends a pause.
        if self.is_paused() {
            self.resume();
        }
        if let Ok(mut g) = self.shared.lock() {
            // Ahead of sessions that are only waiting their turn (a running
            // job is not picked again until it ends).
            g.order.retain(|x| *x != id);
            g.order.insert(0, id);
            g.flags.insert(
                id,
                Flags {
                    forced: true,
                    later: false,
                },
            );
        }
        let _ = self.tx.send(Cmd::Wake);
    }

    /// "Process later": hold this session until "Process now". A running
    /// job stops at once; finished steps and the transcription checkpoint
    /// are kept, so it resumes close to where it was.
    pub fn process_later(&self, id: SessionId) {
        let running = {
            let Ok(mut g) = self.shared.lock() else {
                return;
            };
            if !g.order.contains(&id) {
                g.order.push(id);
            }
            g.flags.insert(
                id,
                Flags {
                    forced: false,
                    later: true,
                },
            );
            g.running == Some(id)
        };
        if running {
            // The queue thread sees the job end, then holds it (`plan`).
            self.worker.stop_job();
        } else {
            self.host.hold(id, WaitReason::Later);
        }
        let _ = self.tx.send(Cmd::Wake);
    }

    /// Drop a session that has not started (it was deleted).
    pub fn remove(&self, id: SessionId) {
        if let Ok(mut g) = self.shared.lock() {
            if g.running != Some(id) {
                g.order.retain(|x| *x != id);
                g.flags.remove(&id);
            }
        }
    }

    /// Re-read the power source now (e.g. the app came to the front).
    pub fn recheck(&self) {
        let _ = self.tx.send(Cmd::Wake);
    }

    /// Queued sessions other than the one running now (carried over when
    /// the queue restarts with new settings).
    pub fn pending_ids(&self) -> Vec<SessionId> {
        self.shared
            .lock()
            .map(|g| {
                g.order
                    .iter()
                    .copied()
                    // A paused running job is stopped when this queue is
                    // dropped, so it moves to the new queue too.
                    .filter(|id| g.paused || Some(*id) != g.running)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.shared.lock().map(|g| g.order.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn flags_of(sh: &Mutex<Shared>, id: SessionId) -> Flags {
    sh.lock()
        .ok()
        .and_then(|g| g.flags.get(&id).copied())
        .unwrap_or_default()
}

/// Hold what may not run now and pick the first session that may.
fn plan(
    sh: &Mutex<Shared>,
    host: &dyn QueueHost,
    on_event: &impl Fn(QueueEvent),
) -> Option<(SessionId, Profile)> {
    let items: Vec<(SessionId, Flags)> = {
        let g = sh.lock().ok()?;
        g.order
            .iter()
            .map(|id| (*id, g.flags.get(id).copied().unwrap_or_default()))
            .collect()
    };
    if items.is_empty() || sh.lock().map(|g| g.paused).unwrap_or(false) {
        return None;
    }
    let decision = power::decide(host.battery_setting(), &host.power());
    let mut next = None;
    for (id, flags) in items {
        match classify(flags, decision) {
            Action::Hold(reason) => {
                if host.hold(id, reason) {
                    on_event(QueueEvent::Held {
                        session_id: id,
                        reason,
                    });
                }
            }
            Action::Run(p) => {
                next = Some((id, p));
                break;
            }
        }
    }
    if let (Some((id, _)), Ok(mut g)) = (next, sh.lock()) {
        g.running = Some(id);
    }
    next
}

impl Drop for FinalizeQueue {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        // A paused job would never end on its own: stop it (it resumes from
        // its checkpoint in the next queue).
        if self.is_paused() {
            self.worker.stop_job();
        }
        // Do not block app exit on a long job: the worker is killed with the
        // supervisor and the job resumes from its checkpoint next launch.
        if let Some(h) = self.handle.take() {
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: Flags = Flags {
        forced: false,
        later: false,
    };
    const NOW: Flags = Flags {
        forced: true,
        later: false,
    };
    const LATER: Flags = Flags {
        forced: false,
        later: true,
    };

    #[test]
    fn classify_follows_policy_and_user_choices() {
        let eff = Decision::Run(Profile::Efficient);
        let low = Decision::Run(Profile::LowPower);
        assert_eq!(classify(NORMAL, eff), Action::Run(Profile::Efficient));
        assert_eq!(classify(NORMAL, low), Action::Run(Profile::LowPower));
        assert_eq!(
            classify(NORMAL, Decision::Wait),
            Action::Hold(WaitReason::Power)
        );
        // Process now overrides waiting for power, for the whole run.
        assert_eq!(
            classify(NOW, Decision::Wait),
            Action::Run(Profile::Efficient)
        );
        assert_eq!(classify(NOW, low), Action::Run(Profile::LowPower));
        // Process later holds even on mains power.
        assert_eq!(classify(LATER, eff), Action::Hold(WaitReason::Later));
    }

    struct FakeHost {
        on_battery: Mutex<bool>,
        held: Mutex<Vec<(SessionId, WaitReason)>>,
    }

    impl QueueHost for FakeHost {
        fn power(&self) -> PowerStatus {
            let b = self.on_battery.lock().map(|g| *g).unwrap_or(false);
            PowerStatus {
                source: if b {
                    power::PowerSource::Battery
                } else {
                    power::PowerSource::Ac
                },
                percent: None,
            }
        }
        fn battery_setting(&self) -> BatterySetting {
            BatterySetting::Wait
        }
        fn wait_reason(&self, _: SessionId) -> Option<WaitReason> {
            None
        }
        fn hold(&self, id: SessionId, reason: WaitReason) -> bool {
            if let Ok(mut g) = self.held.lock() {
                if !g.contains(&(id, reason)) {
                    g.push((id, reason));
                    return true;
                }
            }
            false
        }
        fn release(&self, _: SessionId) {}
    }

    #[test]
    fn plan_holds_on_battery_and_runs_on_power_or_when_forced() {
        let host = FakeHost {
            on_battery: Mutex::new(true),
            held: Mutex::new(Vec::new()),
        };
        let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
        let sh = Mutex::new(Shared {
            order: vec![a, b, c],
            flags: HashMap::from([(a, NORMAL), (b, LATER), (c, NOW)]),
            running: None,
            paused: false,
        });
        let events = Mutex::new(Vec::new());
        let on = |e: QueueEvent| {
            if let Ok(mut g) = events.lock() {
                g.push(e);
            }
        };
        // On battery with "wait": a waits for power, b waits for the user,
        // c was forced and runs at full speed.
        assert_eq!(plan(&sh, &host, &on), Some((c, Profile::Efficient)));
        let held = host.held.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(held, vec![(a, WaitReason::Power), (b, WaitReason::Later)]);
        assert_eq!(events.lock().map(|g| g.len()).unwrap_or(0), 2);
        // Plugged in: a runs; b still waits.
        if let Ok(mut g) = host.on_battery.lock() {
            *g = false;
        }
        assert_eq!(plan(&sh, &host, &on), Some((a, Profile::Efficient)));
        // Holding again reports nothing new.
        assert_eq!(events.lock().map(|g| g.len()).unwrap_or(0), 2);
    }

    #[test]
    fn nothing_starts_while_processing_is_paused() {
        let host = FakeHost {
            on_battery: Mutex::new(false),
            held: Mutex::new(Vec::new()),
        };
        let a = SessionId::new();
        let sh = Mutex::new(Shared {
            order: vec![a],
            flags: HashMap::from([(a, NOW)]),
            running: None,
            paused: true,
        });
        let on = |_: QueueEvent| {};
        // Not even "Process now" (the command resumes first), and nothing
        // is moved to waiting: paused sessions keep their place.
        assert_eq!(plan(&sh, &host, &on), None);
        assert!(host.held.lock().map(|g| g.is_empty()).unwrap_or(false));
        if let Ok(mut g) = sh.lock() {
            g.paused = false;
        }
        assert_eq!(plan(&sh, &host, &on), Some((a, Profile::Efficient)));
    }
}
