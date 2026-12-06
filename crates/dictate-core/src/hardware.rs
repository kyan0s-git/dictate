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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub logical_cores: usize,
    pub total_ram_mb: u64,
    pub has_gpu: bool,
    /// Measured real-time factor of the reference encoder benchmark
    /// (seconds of compute per second of audio; lower is faster).
    pub benchmark_rtf: Option<f32>,
}

impl HardwareProfile {
    pub fn tier(&self) -> Tier {
        let fast = self.benchmark_rtf.map_or(true, |r| r < 0.08);
        if self.has_gpu || (self.total_ram_mb >= 32_000 && self.logical_cores >= 12 && fast) {
            Tier::C
        } else if self.logical_cores >= 6 && self.total_ram_mb >= 15_000 && fast {
            Tier::B
        } else {
            Tier::A
        }
    }

    /// Threads the live pipeline may use (SPEC §12.2: ≤ 2).
    pub fn live_threads(&self) -> usize {
        self.logical_cores.clamp(1, 2)
    }

    /// Threads the worker may use while recording is in progress elsewhere.
    pub fn worker_threads(&self, recording: bool) -> usize {
        if recording {
            self.logical_cores.saturating_sub(2).max(1)
        } else {
            self.logical_cores.max(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(cores: usize, ram: u64, gpu: bool) -> HardwareProfile {
        HardwareProfile {
            logical_cores: cores,
            total_ram_mb: ram,
            has_gpu: gpu,
            benchmark_rtf: None,
        }
    }

    #[test]
    fn tiers() {
        assert_eq!(p(4, 8_000, false).tier(), Tier::A);
        assert_eq!(p(8, 16_000, false).tier(), Tier::B);
        assert_eq!(p(8, 16_000, true).tier(), Tier::C);
        assert_eq!(p(4, 8_000, false).worker_threads(true), 2);
    }
}
