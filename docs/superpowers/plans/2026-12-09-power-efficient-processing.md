# Power-efficient processing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Transcribe on the Apple Neural Engine, use fewer and better-chosen CPU threads everywhere, and let the user choose what happens on battery (efficient, low-power cores, wait until plugged in).

**Architecture:** A pure `decide(setting, power)` in `dictate-service::power` drives the finalize queue. The queue asks it before each job and at every stage boundary; the worker hands control back at each boundary over a new request/response pair. A Mac-only Swift sidecar (`dictate-ane`, FluidAudio) runs the Core ML Parakeet; `dictate-asr::ane::AneAsr` speaks to it and `FailoverAsr` drops to ONNX if it fails.

**Tech Stack:** Rust 1.100 workspace (unsafe denied), Tauri 2 / Svelte 5, Swift 6 + FluidAudio 0.18.6 (macOS 14+, arm64).

**Spec:** `docs/superpowers/specs/2026-12-09-power-efficient-processing-design.md`

## Global Constraints

- No `unsafe` outside a single `#[allow(unsafe_code)]` Win32 call (`GetSystemPowerStatus`).
- macOS reads use `pmset -g batt` and `sysctl -n hw.perflevel{0,1}.logicalcpu`. No IOKit FFI (unsafe is banned). Linux uses `/sys/class/power_supply`.
- Setting `power_on_battery` ∈ `efficient` | `low_power` | `wait`; the default is `efficient`.
- The worker protocol goes to version 2. Worker and app ship together.
- Core ML model `parakeet-tdt-0.6b-v3-coreml` at revision `7dd20fe6b1797d35f5e3307e8b1732d9a178edfe`, every file pinned with its SHA-256, `platforms: ["macos-aarch64"]`.
- The helper never downloads anything: `ModelHub.offlineMode = true`, models loaded with `loadLocal`.
- In-app energy figures are CPU time only (unsafe ban; documented). Whole-chip watts come from `powermetrics` in `scripts/mac-check.sh`.
- `DICTATE_FORCE_POWER=battery|ac` is honoured only in debug builds.

## Review Focus

1. Unplugging mid-job with `wait`: the current stage finishes, the session becomes "Waiting for power", and nothing is redone when power returns. Tested in the queue's handshake test.
2. "Process now" on a waiting session while the battery setting stays `wait`: it runs to completion without pausing again. Tested via `forced` in the queue.
3. The app restarts while a session waits: it is requeued and waits again, and is not marked failed. Tested: `Waiting` needs recovery, and `finalize` accepts `Waiting`.
4. The helper is missing or crashes: transcription continues on ONNX, and the summary or engine line says so. Tested with `FailoverAsr` and a failing primary.
5. The Core ML entry is never offered or picked on Linux or Windows. Tested with the `platforms` filter in `defaults_for` and the catalog.

---

### Task 1: Power policy
**Files:** create `crates/dictate-service/src/power.rs`; modify `crates/dictate-service/src/lib.rs`.
**Produces:**
- `enum PowerSource { Ac, Battery, Unknown }`
- `struct PowerStatus { source, percent: Option<u8> }`
- `enum BatterySetting { Efficient, LowPower, Wait }`, parsed by `BatterySetting::parse(&str)`
- `enum Profile { Efficient, LowPower }` (in dictate-core, serde snake_case)
- `enum Decision { Run(Profile), Wait }`
- `fn decide(BatterySetting, &PowerStatus) -> Decision`
- `fn read() -> PowerStatus`
- parsers `parse_pmset(&str)`, `read_sysfs(&Path)`

- [ ] Tests:
  - `decide` across 3 settings × 3 sources; Unknown counts as power.
  - `parse_pmset` with the AC and battery fixtures.
  - `read_sysfs` with tempdir fixtures (Mains online, a discharging battery, empty).
- [ ] Implement, run `cargo test -p dictate-service power`, commit.

### Task 2: Threads and profiles
**Files:** `crates/dictate-core/src/hardware.rs`, `crates/dictate-bench/src/hardware.rs`.
**Produces:**
- `HardwareProfile { physical_cores: Option<usize>, perf_cores: Option<usize>, efficiency_cores: Option<usize> }`, all serde default.
- `perf_threads(recording) -> usize`: the perf cores, else the physical cores, else the logical cores, capped at 8, minus 2 while recording, minimum 1.
- `low_power_threads() -> usize`: the efficiency cores, else 2.
- [ ] Tests: M2 Pro (8P/4E/12L) gives 8 and 6 while recording, with a low-power value of 4; a 4-core VM without perf info gives 4.

### Task 3: Waiting state and the stage-boundary handshake
**Files:**
- `crates/dictate-core/src/session.rs`: `SessionState::Waiting`, `Transition::Defer` (Finalizing|Recovering|NeedsAttention|Ready → Waiting) and `Transition::Proceed` (Waiting → Finalizing). Waiting needs recovery.
- `crates/dictate-worker/src/protocol.rs`:
  - v2;
  - `Hello { low_power: bool }`;
  - `Event::Boundary { session_id, next }`;
  - `Request::Continue { go: bool }`;
  - `Event::Finished { yielded: bool }`.
- `crates/dictate-worker/src/pipeline.rs`:
  - `ProgressSink::may_continue(&mut self, next: &str) -> bool`, default true;
  - `finalize` returns `Result<bool>` (false = yielded) and accepts Waiting.
- `crates/dictate-worker/src/supervisor.rs`:
  - `WorkerConfig { profile, threads, low_power_threads }`;
  - `set_profile`;
  - `finalize(id, on_event, may_continue) -> Result<JobEnd>`;
  - `taskpolicy -b` on macOS in low power; `nice -n 19` on Linux; Windows idle class.
- `crates/dictate-service/src/queue.rs`: the policy loop with `Cmd::{Run, ProcessNow, Recheck, Stop}` and a 30 s poll.
- [ ] Tests:
  - the state machine;
  - `finalize` yields when the sink says no, then resumes with no stage redone;
  - queue `plan_next` (pure) for later / waiting / forced.

### Task 4: Neural Engine helper and engine
**Files:**
- `sidecars/dictate-ane/` (Package.swift, Sources, Tests);
- `crates/dictate-asr/src/ane.rs` (framing, `AneAsr`, `FailoverAsr`);
- `crates/dictate-worker/src/{models,engines}.rs`;
- `models/manifest/models.json`;
- `scripts/build-sidecars.mjs`;
- `app/src-tauri/tauri.release.conf.json`.

**Wire format:**
- Each frame is a u32 LE header length, then a JSON header, then `n_samples * 4` bytes of f32 LE when the header says so.
- Replies use the same shape and carry no PCM.
- [ ] Tests:
  - frame round trip;
  - `AneAsr` against a fake helper thread over `std::io::pipe`;
  - `FailoverAsr` switches on error and reports it;
  - the manifest platform filter.

### Task 5: Energy report and UI
- The worker records per-stage `{stage, wall_ms, cpu_ms}` through sysinfo `accumulated_cpu_time` for itself and its children. It also records the engine in `energy:{id}`, deleted with the session.
- `dictate-bench energy <wav> <models_dir>`.
- Settings → Power tab.
- "Waiting for power" and "Processing later" status with Process now.
- An engine line in the session facts.
- `scripts/mac-check.sh`.
- Credits in About.
- CHANGELOG 0.3.0.
