//! Energy report (design: power-efficient processing §4): per-stage wall
//! time and CPU time for the worker and the helpers it starts (the notes
//! LLM host, the Neural Engine helper), stored per session in
//! `energy:{id}` and shown on the session page.
//!
//! CPU time is what the OS accounts to these processes. Neural Engine and
//! GPU energy are not in it; `scripts/mac-check.sh` measures whole-chip
//! power with `powermetrics` for that.

use serde::{Deserialize, Serialize};
use std::time::Instant;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageCost {
    pub stage: String,
    pub wall_ms: u64,
    pub cpu_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnergyReport {
    pub stages: Vec<StageCost>,
    /// Where transcription ran: "neural_engine" or "cpu".
    pub asr_hardware: String,
    /// Why it ran on the CPU although the Neural Engine model is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_note: Option<String>,
    /// "efficient" or "low_power" (the last profile used).
    pub profile: String,
    /// The run finished (a later run of the session starts a new report).
    pub complete: bool,
}

impl EnergyReport {
    /// Continue `prior` if it belongs to an unfinished run of this job
    /// (paused for power, or interrupted); start afresh otherwise.
    pub fn resume(prior: Option<EnergyReport>) -> Self {
        match prior {
            Some(p) if !p.complete => p,
            _ => Self::default(),
        }
    }

    pub fn add(&mut self, cost: StageCost) {
        self.stages.push(cost);
    }

    pub fn wall_ms(&self) -> u64 {
        self.stages.iter().map(|s| s.wall_ms).sum()
    }

    pub fn cpu_ms(&self) -> u64 {
        self.stages.iter().map(|s| s.cpu_ms).sum()
    }
}

/// CPU time used by this process and its children (milliseconds).
pub struct CpuMeter {
    sys: System,
    me: Option<Pid>,
}

impl Default for CpuMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuMeter {
    pub fn new() -> Self {
        Self {
            sys: System::new(),
            me: sysinfo::get_current_pid().ok(),
        }
    }

    pub fn total_ms(&mut self) -> u64 {
        let Some(me) = self.me else {
            return 0;
        };
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu(),
        );
        self.sys
            .processes()
            .values()
            .filter(|p| p.pid() == me || p.parent() == Some(me))
            .map(|p| p.accumulated_cpu_time())
            .sum()
    }
}

/// Measures one stage at a time.
pub struct StageTimer {
    meter: CpuMeter,
    start: Option<(Instant, u64)>,
}

impl Default for StageTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl StageTimer {
    pub fn new() -> Self {
        Self {
            meter: CpuMeter::new(),
            start: None,
        }
    }

    pub fn start(&mut self) {
        let cpu = self.meter.total_ms();
        self.start = Some((Instant::now(), cpu));
    }

    /// Leave `paused` out of the running stage's wall time.
    pub fn shift(&mut self, paused: std::time::Duration) {
        if let Some((t0, cpu)) = self.start {
            self.start = Some((t0 + paused, cpu));
        }
    }

    /// The cost since [`StageTimer::start`], if a stage was started.
    pub fn finish(&mut self, stage: &str) -> Option<StageCost> {
        let (t0, c0) = self.start.take()?;
        let cpu = self.meter.total_ms();
        Some(StageCost {
            stage: stage.into(),
            wall_ms: t0.elapsed().as_millis() as u64,
            cpu_ms: cpu.saturating_sub(c0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_run_continues_its_report_and_a_new_run_starts_over() {
        let mut r = EnergyReport::default();
        r.add(StageCost {
            stage: "asr".into(),
            wall_ms: 1000,
            cpu_ms: 3000,
        });
        let resumed = EnergyReport::resume(Some(r.clone()));
        assert_eq!(resumed.stages.len(), 1);
        r.complete = true;
        assert!(EnergyReport::resume(Some(r)).stages.is_empty());
        assert!(EnergyReport::resume(None).stages.is_empty());
    }

    #[test]
    fn the_timer_measures_cpu_spent_in_a_stage() {
        let mut t = StageTimer::new();
        assert!(t.finish("asr").is_none());
        t.start();
        let mut x = 0u64;
        let until = Instant::now() + std::time::Duration::from_millis(300);
        while Instant::now() < until {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        }
        std::hint::black_box(x);
        let c = t.finish("asr");
        let c = c.unwrap_or(StageCost {
            stage: String::new(),
            wall_ms: 0,
            cpu_ms: 0,
        });
        assert_eq!(c.stage, "asr");
        assert!(c.wall_ms >= 300);
        // Linux and macOS account CPU time to the process; allow for the
        // scheduler's granularity.
        assert!(c.cpu_ms >= 150, "{c:?}");
    }
}
