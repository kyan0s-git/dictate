# Dictate

Private, local-first recording, transcription and note-taking for the desktop
(Windows, macOS, Linux). Audio, transcripts and notes stay on your computer,
encrypted at rest. Speech recognition, speaker identification and note
generation all run locally.

The design is in [`docs/SPEC.md`](docs/SPEC.md). This README covers building,
running and releasing.

## What works today

| Area | Status |
|---|---|
| Encrypted library (SQLCipher database, per-session data keys for audio and transcripts so deleting a session crypto-shreds it, master key in the OS keychain or an Argon2id passphrase-wrapped key file) | Implemented, tested |
| Crash-safe audio spool, recovery on launch, retention sweeps | Implemented, tested |
| Recording (mic + system audio on Windows/Linux via cpal) with live captions, pause / resume and bookmarks | Implemented; the capture path is tested in CI through a real PulseAudio server (cpal → ALSA → PulseAudio monitor source). **Not yet tested with a physical microphone or sound card** |
| macOS system audio (Core Audio process tap via cpal 0.18, macOS 14.6+; the app needs macOS 14.2+) | Implemented. The app reads the macOS version: below 14.6 the system-audio option is disabled with a note and only the microphone records; from 14.6 it is offered. Compiled and unit-tested on CI's macOS runner, **not tested on a Mac with real audio** |
| Overlapped speech (where people talk at once) | Optional, experimental: installing the `voxlock-int8` model turns on a pass that extracts each overlapping speaker's voice and transcribes it separately. It recovers 1–3 % more of the words on real meetings but has not lowered WER yet, so it is off by default ([`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)) |
| Import of audio files (symphonia) | Implemented, tested end to end in the app |
| Weak audio (a far-away speaker, low input gain) | Quiet recordings are levelled (up to +30 dB) before the final pass, and live captions follow the room's noise floor. A lecture recorded 22 dB too quietly went from 18.6 to 8.0 % WER (5.8 % at a normal level) on synthetic cases ([`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)) |
| Speaker priorities | Mark one speaker as the main speaker and the notes centre on them, leaving out other people's short side remarks (questions, answers and long contributions stay in); mark a speaker "Leave out of notes" for a TV or a nearby conversation. With the Lecture or talk template the person who talks most is picked automatically, and people near the computer whom speaker detection merged with them are found by voice. Measured on synthetic classrooms only |
| Final pass: VAD, Parakeet / Moonshine ASR (on tiers B and C, Moonshine also re-decodes chunks Parakeet returns too few words for, which took babble WER from 35.5 to 10.0 % and AMI from 22–35 to 18–27 %), pyannote segmentation, 3D-Speaker CAM++ embeddings with second-stage re-clustering, alignment | Implemented (sherpa-onnx), tested end to end with real models on LibriSpeech-built meetings and AMI ([`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)) |
| Battery-aware processing | On battery, recordings are processed efficiently (default), on low-power cores, or held until the computer is plugged in (Settings → Power). Processing can be paused at the end of a step and resumed without redoing work; "Process later" sets a recording aside. Each recording shows how long it took and the CPU time it used |
| Neural Engine transcription (Apple Silicon) | A Swift helper (`sidecars/dictate-ane`, FluidAudio) runs Parakeet on the Neural Engine when its Core ML model is installed, falling back to the CPU if it fails. **Not yet run on a Mac**: `scripts/mac-check.sh` measures its accuracy and energy against the CPU path |
| Listening copy | Each recording also gets a cleaned-up copy for playback (rumble filter, GTCRN denoiser, speech levelling, peak limiter); the transcriber always uses the original. On a speech clip with typing and fan noise added, speech-to-noise went from −5.8 to +8.7 dB |
| Vocabulary and corrections | Per-workspace vocabulary corrects unsure words, and acronyms ("IEA" → IAEA, "I A E A") whatever the recogniser's confidence. "Correct a word" fixes a recording's transcript and notes in one go and can remember the fix |
| Library management | Rename, retype and delete workspaces (moving or deleting their recordings), move recordings between workspaces, select several to move, set aside or delete |
| Sync to a notes folder | One Markdown note per recording with front matter, for Obsidian, Logseq or any editor; follows renames and corrections; optional Git commit and push of only Dictate's files |
| Keyboard shortcuts | Cmd/Ctrl+Shift+R starts or stops a recording from any app; in-app shortcuts for search, import, navigation, recording and playback (press ?) |
| Live online diarization | Not implemented (speakers appear after the final pass) |
| Notes: templates, local LLM (Qwen3 GGUF via llama.cpp in a sidecar process; Metal on Apple Silicon), citations back to the transcript | Implemented; every item and every summary sentence must be supported by the cited transcript, unsupported ones are dropped and the count shown |
| Search (FTS5), tags, speaker rename, export (Markdown, TXT, SRT, VTT, JSON) with redaction of emails, phone, SSN and card numbers | Implemented; redaction does not detect names |
| Model manager: catalog, resumable downloads, SHA-256 verification | Implemented, tested with real downloads |
| Hardware tiers | Calibrated against measured end-to-end speed on one reference machine, then corrected by each machine's own measured speed after real jobs ([`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)) |
| Cloud LLM option | Not implemented (by design for v1) |
| Auto-update | Wired; needs the signing key configured ([`docs/RELEASING.md`](docs/RELEASING.md)) |

## Layout

```
crates/
  dictate-core      domain types, errors, settings
  dictate-crypto    key management, AEAD, Argon2id
  dictate-audio     capture, resampling, encrypted spool
  dictate-store     encrypted SQLite store, FTS, retention
  dictate-asr       ASR engines (sherpa-onnx), live captions
  dictate-diar      segmentation + speaker embeddings + clustering
  dictate-align     word/speaker alignment
  dictate-llm       notes engine, prompts, grounding; LLM host protocol
  dictate-llm-host  sidecar process that runs llama.cpp
  dictate-worker    sidecar process for the final pass (resumable pipeline)
  dictate-service   app services used by the shell (recording, import, export, models, queue)
  dictate-bench     WER / DER scoring and the hardware probe
app/                Tauri 2 shell (src-tauri) and Svelte 5 UI (src)
models/manifest/    pinned model catalog (URLs, sizes, SHA-256, licences)
scripts/            release and build tooling
```

Three processes run at once: the app, the **worker** (final-pass ASR and
diarization) and the **LLM host**. The LLM must stay in its own process; see
[ADR 0001](docs/adr/0001-llm-sidecar.md).

## Install or upgrade from source

One command builds Dictate from this checkout and installs it, or upgrades
the copy you already have:

```bash
scripts/upgrade.sh
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\upgrade.ps1
```

`upgrade.sh` is for macOS and Linux, `upgrade.ps1` for Windows. Each one:

1. checks the build tools;
2. refuses to run while Dictate is open;
3. pulls the latest source (`git pull --ff-only`, skipped if you have local changes);
4. builds the app;
5. copies the library database and key file to
   `backups/pre-upgrade-<old>-to-<new>-<time>/` in the data folder;
6. installs over the old app;
7. checks the installed app, then deletes the build files and downloaded
   dependencies from this checkout. `--keep` (`-Keep`) leaves them.

It stops early when the installed app is already this version. `--force`
(`-Force`) builds it anyway.

On a new computer you can also run `sh setup.sh` (Windows: `setup.ps1`), which
does the same without looking for a newer version first.

The scripts install to these places:

- macOS: `/Applications/Dictate.app`.
- Linux: a `.deb` or `.rpm` package, chosen from your system. Without
  either it installs an AppImage to `~/.local/bin`.
- Windows: the NSIS installer, run silently.

Recordings, transcripts, notes, models and settings live in the data
folder, which an upgrade never writes to:

- macOS: `~/Library/Application Support/dev.dictate.app`
- Linux: `~/.local/share/dev.dictate.app`
- Windows: `%APPDATA%\dev.dictate.app`

The new version upgrades the database the first time it opens it. The
scripts refuse to install an older version over a newer one unless you pass
`--allow-downgrade` (`-AllowDowngrade`). Other options are listed by
`--help` (`Get-Help scripts\upgrade.ps1`).

The same scripts also remove things. They list what they will remove, with
sizes, and ask before each step:

| Option | Removes | Keeps |
|---|---|---|
| `--clean` (`-Clean`) | this checkout's builds and downloaded dependencies (`target/`, `node_modules/`, sidecar builds, downloaded eval models), so the checkout is as freshly cloned | the installed app and your library |
| `--uninstall` (`-Uninstall`) | everything `--clean` removes, plus the app, its caches, web view data, window state and (macOS) privacy permissions, and the Rust toolchain this project pinned if it is not your default | your library |
| `--uninstall --delete-library` | everything above, plus the library and its key in the keychain. It always asks you to type DELETE | nothing |
| `--uninstall --remove-checkout` | everything `--uninstall` removes, then this source folder, the script included | your library, unless combined with `--delete-library` |

Rust, Node, CMake and Xcode are left alone: you installed them, and other
projects may use them.

On Apple Silicon, if the Neural Engine helper does not build (for example
SwiftPM fails to download one of its packages), the build retries with a
fresh package state, then carries on without it. Dictate then transcribes on
the CPU. Set `DICTATE_REQUIRE_ANE=1` to make that a hard failure.

## Build and run

Requirements: Rust (the version pinned in `rust-toolchain.toml`; rustup installs it), Node 22+, CMake and a C++ compiler (for llama.cpp),
and on Linux `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libasound2-dev`.

```bash
cd app && npm ci && cd ..
```

```bash
node scripts/build-sidecars.mjs --profile dev
```

```bash
cd app && npm run tauri dev
```

`build-sidecars.mjs` builds the worker and the LLM host **in separate cargo
invocations** and copies them to `app/src-tauri/binaries/`. In development
the app also finds a `dictate-worker` next to its own executable in
`target/debug`; build the LLM host separately there too:

```bash
cargo build -p dictate-worker --features sherpa
```

```bash
cargo build -p dictate-llm-host --features llama
```

Never `cargo build -p dictate-worker -p dictate-llm-host --features ...` in
one command: feature unification links llama.cpp into the worker and it
crashes.

On Apple Silicon, `build-sidecars.mjs` also builds the Neural Engine helper
with `swift build` (Xcode 16 or the Swift 6 toolchain, macOS 14+). Without
Swift the app still works and transcribes on the CPU. After building, run
`scripts/mac-check.sh` once: it checks the helper against the CPU path for
accuracy and energy and writes `mac-check/mac-check-report.json`.

### Tests

```bash
cargo test --workspace
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

```bash
cd app && npm run check
```

```bash
node --test scripts/release-lib.test.mjs
```

### Diagnostics

`dictate-worker --check-models <data_dir> [A|B|C]` loads every model the
tier needs and reports what is missing. `dictate-bench probe` prints the
hardware profile and chosen tier.

## Releasing

Run the **Release** workflow from the Actions tab. It bumps the version from
conventional commits, updates the changelog, tags, and builds signed
installers for every platform. Details and the secrets it needs are in
[`docs/RELEASING.md`](docs/RELEASING.md).

## Licences

The code is currently marked `UNLICENSED` (all rights reserved) in `Cargo.toml`. Models are downloaded at runtime under
their own licences; see [`docs/compliance/MODEL_LICENSES.md`](docs/compliance/MODEL_LICENSES.md).
