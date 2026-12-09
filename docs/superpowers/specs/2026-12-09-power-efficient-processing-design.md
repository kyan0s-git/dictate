# Power-efficient processing — design

Status: proposed, 2026-12-09. Target release: 0.3.0.

## Why

The owner uses Dictate on a MacBook Pro (M2 Pro). Processing a recording
pegs every core and draws about 60 W; at 40 % charge macOS estimated under
30 minutes of battery left. Quality must not drop to fix this. Dictate is
heading for a free and open-source release, built first for its owner and
people like them, in many settings (lectures, meetings, interviews, videos),
so the fix has to hold up across machines and not only on one laptop.

## Goals

1. On Apple Silicon, transcribe on the Neural Engine instead of the CPU
   cores, with the same model (Parakeet TDT 0.6B v3) and the same accuracy.
   This is the main lever and is used on battery and on power alike.
2. Three battery behaviours, chosen in Settings, each usable on every
   platform where it makes sense:
   - **Efficient** (default): full speed using the Neural Engine and the
     tuned CPU path below.
   - **Low-power cores**: slower, cool and quiet; on a Mac the worker runs
     on the efficiency cores.
   - **Wait until plugged in**: recordings queue until the computer is on
     power, with a "Process now" button per recording.
3. Stop wasting CPU everywhere (all platforms): fewer, better-chosen threads
   instead of every logical core.
4. Make energy use measurable in the app, so the saving is confirmed on the
   owner's Mac rather than assumed.

## Non-goals

- Running diarization, VAD or live captions on the Neural Engine. They are
  small next to transcription; revisit only if the energy report says
  otherwise.
- A general "process later" feature for any recording. This design adds the
  waiting state and the "Process now" button that such a feature would
  reuse, but the manual toggle belongs to the features project.
- GPU or NPU acceleration on Windows and Linux.
- Audio clean-up for playback (separate project; see the end).

## Anti-goals (a failure even if it works)

- Higher WER than the CPU path on the eval set. Same model, so any
  regression means a conversion or decoding bug.
- Silently falling back to the CPU path. A fallback must be visible
  (SPEC §11.3 rule 3: fail visible, not silent).
- Writing decrypted audio to disk to hand it to the helper.
- Letting the helper download models on its own, bypassing the pinned
  SHA-256 checks.
- Breaking the Windows, Linux or Intel Mac builds.

## Constraints

- macOS: the Core ML path needs macOS 14+ and Apple Silicon. The app
  supports macOS 14.2+, so every Apple Silicon Mac that runs Dictate
  qualifies. Intel Macs use the tuned CPU path.
- Licences: the Core ML conversion
  (`FluidInference/parakeet-tdt-0.6b-v3-coreml`) is CC-BY-4.0, like the
  ONNX model; credit it in About next to the existing Parakeet attribution.
  The FluidAudio Swift SDK's licence must be confirmed as OSI-compatible
  (expected Apache-2.0) before it is added; if it is not, write the decoder
  against Core ML directly (see Approaches).
- Offline and verified: model files come through Dictate's installer, from
  a pinned Hugging Face revision, each file checked against a pinned
  SHA-256.
- Builds: macOS builds need the Swift toolchain (in Xcode Command Line
  Tools, already required). No other platform's build changes.
- Nothing here can be measured in this repository's Linux CI. Correctness
  and energy on a real Mac are checked by a script the owner runs
  (Verification).

## Approaches considered

1. **Swift helper on the Neural Engine (chosen).** A small Mac-only
   sidecar, `dictate-ane`, built on FluidAudio, runs the Core ML conversion
   of the same Parakeet model. The worker talks to it like it talks to the
   LLM host. The makers report ~110× real time on an M4 Pro. Costs: Swift
   in the Mac build and a second transcription path to maintain.
2. **sherpa-onnx with ONNX Runtime's Core ML provider.** Nearly a one-line
   change, but the transducer's ops often fall back to the CPU, and int8
   models do not run on the Neural Engine through it, so the saving is
   unpredictable. Kept as a one-hour experiment only, not built on.
3. **CPU tuning only.** Certain and cross-platform but modest: same work,
   less waste. Included anyway as goal 3, and it is the whole saving on
   Windows, Linux and Intel Macs.

The owner chose 1, with 3 included and 2 as a quick fallback test.

## Design

### 1. Power policy (service)

- A `PowerSource` reader in `dictate-service`: on battery or on power, and
  charge percentage. macOS: IOKit power-source API. Linux:
  `/sys/class/power_supply`. Windows: `GetSystemPowerStatus`. Unknown
  (desktops, errors) counts as on power. Polled every 30 s, plus on app
  focus.
- Setting `power_on_battery` = `efficient` | `low_power` | `wait`
  (default `efficient`). On power, the profile is always `efficient`.
- A pure function decides what the queue does:
  `decide(setting, power) -> Run(Profile::Efficient | Profile::LowPower) | Wait`.
  It is unit-tested for every combination.
- The finalize queue checks `decide` before starting a job and again after
  each stage. Stages are already checkpointed in the `jobs` table, so
  pausing between stages loses no work.
  - `Wait` before a job: the session gets a new state, `waiting_power`
    ("Waiting for power"). It stays queued in order and starts when power
    returns or when the user presses **Process now**.
  - `Wait` after a stage: finish the stage, then wait.
  - Profile change mid-job: the supervisor restarts the worker with the
    new profile at the next stage boundary. Threads and priority are fixed
    when the worker starts (`Hello`), so a restart is the simple, safe way.
- **Process now** overrides `wait` for that one session, for the rest of
  its run.

### 2. Profiles (worker)

- **Efficient**:
  - Transcription goes to the Neural Engine helper when it is available.
  - CPU stages use `perf_threads`: the performance-core count on Apple
    Silicon (`sysctl hw.perflevel0.logicalcpu`), else physical cores,
    capped at 8. This replaces `worker_threads`, which used every logical
    core. While recording, subtract 2 as today.
  - The notes model stays on the GPU (Metal) as today.
- **Low power**:
  - macOS: launch the worker under `taskpolicy -b` (background QoS:
    efficiency cores, throttled I/O) instead of `nice`, with threads set to
    the efficiency-core count (`hw.perflevel1.logicalcpu`).
  - Linux and Windows: lowest priority and 2 threads.
  - The Neural Engine helper is still used if available; it is both faster
    and lower power than any CPU option.
  - The notes model drops one size (the tier A model) and uses half the
    threads.
- If sherpa-onnx exposes ONNX Runtime's "allow spinning" option, turn it
  off in both profiles; idle threads spin-waiting burn power for nothing.
  If it is not exposed, leave it (builder's call).

### 3. Neural Engine transcriber (`dictate-ane`)

- **Where:** a Swift package at `sidecars/dictate-ane/`, macOS arm64 only.
  `scripts/build-sidecars.mjs` builds it with `swift build -c release` when
  the target is `aarch64-apple-darwin` and copies it next to the other
  sidecars. `tauri.release.conf.json` lists it for that target only.
- **Protocol:** the worker starts it on first use and keeps it alive for
  the job, over stdin/stdout like the LLM host.
  - Requests are length-prefixed JSON headers followed by raw
    little-endian f32 PCM: 16 kHz mono, never written to disk.
  - Messages: `hello {models_dir}` → `ready {model_id, compute_units}`;
    `transcribe {offset_ms, n_samples}` + PCM → `result {tokens[],
    timestamps[], text}`; `shutdown`.
- **Rust side:** `AneAsr` in `dictate-asr` implements `AsrEngine`. Its
  output goes through the existing `tokens_to_words`, so word splitting
  (including today's bare word-marker fix) is shared with the ONNX path.
  Its chunking properties match `SherpaAsr` for Parakeet
  (`prefers_single_speaker_chunks = true`, the same `max_chunk_secs`), so
  long-form decoding, chunk barriers and the sparse-chunk retry behave
  identically.
- **Selection:**
  - `engines::load_final_asr` picks `AneAsr` when all of these hold: the
    platform is macOS arm64, the Core ML model is installed, and the
    helper's `hello` succeeds.
  - Otherwise it uses the ONNX model.
  - If the helper fails mid-job, that job continues on the ONNX path.
  - The engine used is recorded in `model_ids` as today. A fallback is
    shown in the session ("Transcribed on the CPU: the Neural Engine was
    not available").
- **Models:**
  - New manifest entry `parakeet-tdt-0.6b-v3-coreml`, role `final_asr`,
    tiers B and C, `platforms: ["macos-aarch64"]` (a new optional field;
    entries without it are on every platform).
  - The `.mlmodelc` bundles are directories, so the manifest lists every
    file inside the ones FluidAudio loads, each with size and SHA-256, at a
    pinned repo revision.
  - On Apple Silicon this entry is recommended instead of the ONNX Parakeet
    entry. The ONNX one stays installable as the fallback and is
    recommended too (the fallback must exist offline).
  - FluidAudio's own model download is never called. The helper loads from
    the directory Dictate passes.
- **Hotwords:** the ONNX path supports workspace vocabulary only through
  sherpa's hotword stream for models that support it, and Parakeet TDT
  through sherpa does not today. No change in behaviour; vocabulary
  correction after decoding works the same for both engines.

### 4. Energy report

- The worker records, per stage, wall time and CPU time. CPU time comes
  from `getrusage` for itself and its children; on Windows,
  `GetProcessTimes`.
- On macOS it also records energy from `proc_pid_rusage`, including the
  helper and the LLM host (by pid), if the OS exposes an energy field.
  Otherwise it reports CPU time only. Builder verifies which `rusage_info`
  version carries it.
- Stored per session in a new `energy` setting (`energy:{id}`, deleted with
  the session like the other per-session settings) and shown in the
  session page under the transcript's model line: "Processed in 1 min 40 s
  · 3 min CPU · Neural Engine".
- `dictate-bench energy <audio>` runs one file through both engines and
  prints the per-stage numbers side by side, for the verification script.

### 5. Settings and UI

- Settings → **Power** (new tab):
  - "On battery" with the three choices and one plain sentence each:
    - Efficient: "Full speed, using the Neural Engine where available."
    - Low-power cores: "Slower, but cool and quiet. A one-hour recording
      takes about 15–25 minutes."
    - Wait until plugged in: "Recordings wait until the computer is
      charging. You can still process one now."
  - Below them, the current power source and which engine transcription
    uses ("Neural Engine" / "CPU").
- Library and session status: "Waiting for power" (amber dot) with a
  **Process now** button on the session page.

## Verification

- **Linux CI and local:** unit tests for
  - `decide`;
  - the power-source parsers (fixtures for `/sys` files);
  - thread-count selection;
  - the helper protocol framing (Rust side, with a fake helper binary);
  - `AneAsr` output mapping through `tokens_to_words`;
  - the queue's wait / resume / process-now transitions;
  - the store's `waiting_power` state and `energy:` cleanup.
- **Swift:** `swift test` for the helper's framing and its handling of an
  empty or invalid request.
- **On the owner's Mac** (`scripts/mac-check.sh`, run once per change to
  the helper):
  1. builds everything;
  2. downloads the eval set and runs `examples/eval` with the Core ML
     engine and the ONNX engine on the same cases;
  3. runs `dictate-bench energy` on a 10-minute file both ways, while
     sampling `sudo powermetrics --samplers cpu_power,gpu_power,ane_power`.
     That tool is the only source of whole-chip watts including the Neural
     Engine and GPU; the in-app figure covers the CPU only. It needs the
     owner's password once (builder's call);
  4. writes one JSON report to send back.

  The script builds the eval set with the repo's own generators
  (`crates/dictate-bench/eval/`) and the same seeds, so its numbers match
  the ones in `docs/BENCHMARKS.md` (builder's call).

  Ship gate: Core ML WER within 0.3 points (absolute) of ONNX on every
  case, and lower CPU time and energy.
- **Battery behaviours:** tested by forcing the power reading through a
  debug environment variable (`DICTATE_FORCE_POWER=battery|ac`), honoured
  in debug builds only.

## Left to the builder

- FluidAudio version to pin, its API for loading from a local directory,
  and whether its batch API returns token timings. If it does not, the
  helper decodes with the Core ML models directly.
- Which `.mlmodelc` bundles that version loads, and the repo revision to
  pin.
- The IOKit, `/sys` and Win32 power-source details.
- Whether ONNX Runtime spinning can be turned off through sherpa-onnx.
- The `rusage_info` version and field for energy on macOS.

## Next project (not in this design)

Audio clean-up for listening: keep the original for transcription, make an
enhanced copy for playback and for the transcriber only where a test shows
it helps. Scenarios to build as eval cases:
- a speaker across the room, and one right at the computer;
- typing on the computer;
- people talking nearby;
- objects knocking around the computer;
- a video with loud music and sound effects over the speaker.

Then the features project (CRUD for projects and sessions, process later,
Obsidian and Git export, keyboard shortcuts, fuller settings).
