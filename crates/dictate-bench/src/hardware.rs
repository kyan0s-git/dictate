//! First-run hardware probe (SPEC §10.2 step 2, §12.1): cores, RAM, and a
//! short CPU benchmark approximating a speech-encoder workload.

use dictate_core::HardwareProfile;
use std::time::Instant;

pub fn total_ram_mb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for line in s.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    let kb: u64 = rest
                        .trim()
                        .trim_end_matches(" kB")
                        .trim()
                        .parse()
                        .unwrap_or(0);
                    return kb / 1024;
                }
            }
        }
    }
    // Other platforms: the app supplies RAM from the OS API (sysinfo) instead.
    0
}

/// Seconds of compute per second of "audio" for a fixed matmul workload
/// sized like one second of a ~100M-parameter encoder at int8-ish cost.
pub fn encoder_rtf() -> f32 {
    let n = 192usize;
    let a: Vec<f32> = (0..n * n).map(|i| (i % 7) as f32 * 0.1).collect();
    let b: Vec<f32> = (0..n * n).map(|i| (i % 5) as f32 * 0.1).collect();
    let mut c = vec![0.0f32; n * n];
    let iters = 20;
    let t = Instant::now();
    for _ in 0..iters {
        for i in 0..n {
            for k in 0..n {
                let aik = a[i * n + k];
                for j in 0..n {
                    c[i * n + j] += aik * b[k * n + j];
                }
            }
        }
    }
    std::hint::black_box(&c);
    let secs = t.elapsed().as_secs_f32();
    // NOT calibrated: a naive f32 matmul timing scaled by 4 as a cheap proxy
    // for encoder speed. On a 2026 cloud VM it measured ≈ 0.005. The tier
    // thresholds in `Tier` are placeholders until this is calibrated against
    // real encoder RTF on reference machines (docs/BENCHMARKS.md).
    secs / iters as f32 * 4.0
}

pub fn probe(has_gpu: bool) -> HardwareProfile {
    HardwareProfile {
        logical_cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        total_ram_mb: total_ram_mb(),
        has_gpu,
        benchmark_rtf: Some(encoder_rtf()),
    }
}
