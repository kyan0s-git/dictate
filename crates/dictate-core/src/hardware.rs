//! Hardware tiers (SPEC §12.1). The tier is chosen by the first-run benchmark
//! and can be overridden by the user.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    /// 4 cores, 8 GB, CPU only.
    A,
    /// 6–8 cores, 16 GB, iGPU/NPU.
    B,
    /// Discrete GPU or 32 GB+.
    C,
}

/// Library setting under which the worker stores the measured final-pass
/// RTF for `tier` on this machine.
pub fn final_rtf_setting(tier: Tier) -> String {
    format!("perf.final_rtf.{tier:?}")
}

/// Fold a new final-pass RTF measurement into the stored one (an
/// exponential average, so one unusual job does not flip the tier).
pub fn record_final_rtf(old: Option<f32>, new: f32) -> f32 {
    match old {
        Some(o) if o.is_finite() && o > 0.0 => o * 0.7 + new * 0.3,
        _ => new,
    }
}

/// Final pass (diarization + ASR) must run at or below this real-time factor
/// on the chosen tier: 10 minutes for a 60-minute recording (SPEC §12.3).
pub const FINAL_PASS_BUDGET_RTF: f32 = 0.17;

/// Calibration reference: final-pass RTF of each tier's default models,
/// measured end to end with `dictate-service --example eval` over 13
/// LibriSpeech cases (2,024 s of audio) on a 4-vCPU x86-64 cloud VM with
/// 16 GB RAM and no GPU (docs/BENCHMARKS.md). Tier C runs the same speech
/// models as B (it differs in the notes LLM).
const REF_FINAL_RTF: [f32; 3] = [0.164, 0.199, 0.199];

/// The throughput probe (`dictate_bench::hardware::throughput_rtf`) on the
/// reference VM that measured [`REF_FINAL_RTF`]: median of 15 runs of
/// `dictate-bench probe` while it was otherwise idle (spread ±20%).
pub const REF_PROBE_RTF: f32 = 0.000_182;

/// RAM each tier needs (MB): B adds Parakeet (~0.7 GB) and an 8k-context
/// LLM; C runs Qwen3-4B (~2.5 GB) for notes.
const MIN_RAM_MB: [u64; 3] = [0, 12_000, 24_000];

fn idx(t: Tier) -> usize {
    match t {
        Tier::A => 0,
        Tier::B => 1,
        Tier::C => 2,
    }
}

/// How hard the worker may run (the power policy in `dictate-service`
/// chooses one per job).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Full speed with the fewest wasted cycles: performance cores only,
    /// transcription on the Neural Engine where there is one.
    #[default]
    Efficient,
    /// Slow and cool: efficiency cores (or two threads), lowest priority,
    /// a smaller notes model.
    LowPower,
}

/// Threads for CPU stages never go past this: beyond it the speech models
/// gain little and every extra thread costs power.
pub const MAX_WORKER_THREADS: usize = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub logical_cores: usize,
    /// Physical cores (without SMT siblings), when known.
    #[serde(default)]
    pub physical_cores: Option<usize>,
    /// Apple Silicon: performance cores (`hw.perflevel0.logicalcpu`).
    #[serde(default)]
    pub perf_cores: Option<usize>,
    /// Apple Silicon: efficiency cores (`hw.perflevel1.logicalcpu`).
    #[serde(default)]
    pub efficiency_cores: Option<usize>,
    pub total_ram_mb: u64,
    /// A GPU the notes LLM can use (Metal on Apple Silicon). The speech
    /// models run on the CPU, so a GPU only matters for tier C's larger LLM.
    pub has_gpu: bool,
    /// Throughput probe: seconds of compute per unit of encoder-like work
    /// with all cores busy (lower is faster).
    pub benchmark_rtf: Option<f32>,
    /// Final-pass RTFs measured on this machine by real jobs, per tier
    /// (the worker records them; see `record_final_rtf`).
    #[serde(default)]
    pub measured_final_rtf: Vec<(Tier, f32)>,
}

impl HardwareProfile {
    /// Expected final-pass RTF for `tier` on this machine: measured if a
    /// job has run at that tier, else scaled from another tier's
    /// measurement, else from the probe, else unknown.
    pub fn predicted_final_rtf(&self, tier: Tier) -> Option<f32> {
        let reference = REF_FINAL_RTF[idx(tier)];
        if let Some(&(_, r)) = self.measured_final_rtf.iter().find(|(t, _)| *t == tier) {
            return Some(r);
        }
        if let Some(&(t, r)) = self.measured_final_rtf.first() {
            return Some(r * reference / REF_FINAL_RTF[idx(t)]);
        }
        self.benchmark_rtf
            .filter(|p| p.is_finite() && *p > 0.0)
            .map(|p| reference * p / REF_PROBE_RTF)
    }

    /// The highest tier this machine runs within budget: enough RAM, the
    /// final pass at or below [`FINAL_PASS_BUDGET_RTF`], and for C a GPU
    /// for the LLM or 12+ cores. Without a probe or measurement, cores and
    /// RAM decide alone.
    pub fn tier(&self) -> Tier {
        let fits = |t: Tier| {
            self.total_ram_mb >= MIN_RAM_MB[idx(t)]
                && match self.predicted_final_rtf(t) {
                    Some(r) => r <= FINAL_PASS_BUDGET_RTF,
                    None => self.logical_cores >= if t == Tier::B { 6 } else { 12 },
                }
        };
        if fits(Tier::C) && (self.has_gpu || self.logical_cores >= 12) {
            Tier::C
        } else if fits(Tier::B) {
            Tier::B
        } else {
            Tier::A
        }
    }

    /// Threads the live pipeline may use (SPEC §12.2: ≤ 2).
    pub fn live_threads(&self) -> usize {
        self.logical_cores.clamp(1, 2)
    }

    /// Threads for the worker's CPU stages in the efficient profile: the
    /// performance cores on Apple Silicon, else the physical cores, else the
    /// logical ones, capped at [`MAX_WORKER_THREADS`]. SMT siblings and
    /// efficiency cores add heat, not speed, to these models. Two fewer
    /// while a recording is running.
    pub fn perf_threads(&self, recording: bool) -> usize {
        let n = self
            .perf_cores
            .or(self.physical_cores)
            .unwrap_or(self.logical_cores)
            .clamp(1, MAX_WORKER_THREADS);
        if recording {
            n.saturating_sub(2).max(1)
        } else {
            n
        }
    }

    /// Threads in the low-power profile: the efficiency cores on Apple
    /// Silicon (the worker is confined to them), else two.
    pub fn low_power_threads(&self) -> usize {
        self.efficiency_cores
            .unwrap_or(2)
            .clamp(1, 4)
            .min(self.logical_cores.max(1))
    }

    pub fn threads_for(&self, profile: Profile) -> usize {
        match profile {
            Profile::Efficient => self.perf_threads(false),
            Profile::LowPower => self.low_power_threads(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(cores: usize, ram: u64, gpu: bool, probe: Option<f32>) -> HardwareProfile {
        HardwareProfile {
            logical_cores: cores,
            physical_cores: None,
            perf_cores: None,
            efficiency_cores: None,
            total_ram_mb: ram,
            has_gpu: gpu,
            benchmark_rtf: probe,
            measured_final_rtf: Vec::new(),
        }
    }

    #[test]
    fn reference_machine_is_tier_a() {
        // The machine the constants were measured on: B would take 0.199.
        let m = p(4, 16_000, false, Some(REF_PROBE_RTF));
        assert_eq!(m.tier(), Tier::A);
        assert_eq!(m.predicted_final_rtf(Tier::B), Some(0.199));
    }

    #[test]
    fn faster_machines_move_up() {
        // 1.5x the reference throughput: B at 0.133 fits the budget.
        assert_eq!(
            p(8, 16_000, false, Some(REF_PROBE_RTF / 1.5)).tier(),
            Tier::B
        );
        // Same speed but not enough RAM for B.
        assert_eq!(
            p(8, 8_000, false, Some(REF_PROBE_RTF / 1.5)).tier(),
            Tier::A
        );
        // C needs the RAM and a GPU for the LLM (or many cores).
        assert_eq!(
            p(10, 32_000, true, Some(REF_PROBE_RTF / 1.5)).tier(),
            Tier::C
        );
        assert_eq!(
            p(10, 32_000, false, Some(REF_PROBE_RTF / 1.5)).tier(),
            Tier::B
        );
    }

    #[test]
    fn measurements_override_the_probe() {
        let mut m = p(8, 16_000, false, Some(REF_PROBE_RTF / 2.0));
        assert_eq!(m.tier(), Tier::B);
        // Real B jobs ran slower than the budget: drop to A.
        m.measured_final_rtf = vec![(Tier::B, 0.25)];
        assert_eq!(m.tier(), Tier::A);
        // Fast A jobs predict B by the reference ratio: 0.1 * 0.199/0.164.
        m.measured_final_rtf = vec![(Tier::A, 0.1)];
        assert!((m.predicted_final_rtf(Tier::B).unwrap_or(0.0) - 0.121).abs() < 1e-3);
        assert_eq!(m.tier(), Tier::B);
    }

    #[test]
    fn without_a_probe_cores_and_ram_decide() {
        assert_eq!(p(4, 8_000, false, None).tier(), Tier::A);
        assert_eq!(p(8, 16_000, false, None).tier(), Tier::B);
        assert_eq!(p(4, 8_000, false, None).perf_threads(true), 2);
    }

    #[test]
    fn averaging() {
        assert_eq!(record_final_rtf(None, 0.2), 0.2);
        assert!((record_final_rtf(Some(0.1), 0.2) - 0.13).abs() < 1e-6);
    }

    #[test]
    fn threads_use_performance_cores_not_every_core() {
        // M2 Pro: 8 performance + 4 efficiency cores.
        let mut m2 = p(12, 16_000, true, None);
        m2.perf_cores = Some(8);
        m2.efficiency_cores = Some(4);
        assert_eq!(m2.perf_threads(false), 8);
        assert_eq!(m2.perf_threads(true), 6);
        assert_eq!(m2.low_power_threads(), 4);
        assert_eq!(m2.threads_for(Profile::LowPower), 4);
        // A 4-vCPU VM without topology info.
        let vm = p(4, 16_000, false, None);
        assert_eq!(vm.perf_threads(false), 4);
        assert_eq!(vm.low_power_threads(), 2);
        // 16 physical / 32 logical: capped.
        let mut big = p(32, 64_000, false, None);
        big.physical_cores = Some(16);
        assert_eq!(big.perf_threads(false), MAX_WORKER_THREADS);
        // One core.
        assert_eq!(p(1, 4_000, false, None).low_power_threads(), 1);
    }
}
