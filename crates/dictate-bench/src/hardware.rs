//! First-run hardware probe (SPEC §10.2 step 2, §12.1): cores, RAM, and a
//! short multi-core benchmark approximating a speech-encoder workload.

use dictate_core::HardwareProfile;
use std::time::Instant;

pub fn total_ram_mb() -> u64 {
    let mut s = sysinfo::System::new();
    s.refresh_memory();
    s.total_memory() / (1024 * 1024)
}

/// One unit of encoder-like work: a naive f32 matmul.
fn matmul_unit(iters: usize) {
    let n = 192usize;
    let a: Vec<f32> = (0..n * n).map(|i| (i % 7) as f32 * 0.1).collect();
    let b: Vec<f32> = (0..n * n).map(|i| (i % 5) as f32 * 0.1).collect();
    let mut c = vec![0.0f32; n * n];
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
}

/// Throughput probe: the same work on every core at once, reported as
/// seconds per unit of work for the whole machine (lower is faster). ASR
/// and diarization use all cores, so whole-machine throughput (not one
/// core's speed) is what predicts the final pass; `dictate_core::hardware`
/// scales its measured reference by this number.
pub fn throughput_rtf() -> f32 {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    // About 0.3 s a round on a 4-core laptop: short rounds are dominated by
    // scheduler and clock-ramp noise.
    let iters = 400;
    // Warm up caches and clocks.
    matmul_unit(1);
    // Best of five rounds: other processes and clock ramps only ever
    // slow a round down, so the fastest is the most repeatable.
    (0..5)
        .map(|_| {
            let t = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| matmul_unit(iters));
                }
            });
            t.elapsed().as_secs_f32() / (iters * threads) as f32
        })
        .fold(f32::INFINITY, f32::min)
}

/// A GPU the notes LLM can use: Metal on Apple Silicon (the LLM host is
/// built with llama.cpp's Metal backend there). Other GPUs are not used by
/// any engine yet, so they do not count.
pub fn has_llm_gpu() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// `sysctl -n <name>` as a number (macOS core topology).
fn sysctl_usize(name: &str) -> Option<usize> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .arg("-n")
        .arg(name)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

pub fn probe() -> HardwareProfile {
    HardwareProfile {
        logical_cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        physical_cores: sysinfo::System::physical_core_count(),
        perf_cores: sysctl_usize("hw.perflevel0.logicalcpu"),
        efficiency_cores: sysctl_usize("hw.perflevel1.logicalcpu"),
        total_ram_mb: total_ram_mb(),
        has_gpu: has_llm_gpu(),
        benchmark_rtf: Some(throughput_rtf()),
        measured_final_rtf: Vec::new(),
    }
}
