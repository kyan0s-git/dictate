# Changelog

All notable changes to Dictate. Generated from conventional commits by scripts/bump-version.mjs.

## 0.1.0 (2026-12-07)

First release. Everything runs on this computer; see `docs/BENCHMARKS.md` for measured accuracy and `README.md` for what is and is not tested.

### Features

- Recording from the microphone and system audio (Windows, Linux; macOS 14.6 and later), with live captions and a crash-safe encrypted spool. On macOS below 14.6 the system-audio option is disabled and the microphone still records.
- Import of audio and video files.
- Final pass: voice activity detection, Parakeet (tiers B/C) or Moonshine (tier A) transcription, speaker diarization with second-stage re-clustering, word alignment.
- Notes from a local LLM (Qwen3 via llama.cpp in a separate process), with every item checked against the transcript it cites.
- Encrypted library (SQLCipher, per-session keys), search, tags, speaker rename, export to Markdown, TXT, SRT, VTT and JSON with redaction.
- Model manager with resumable, SHA-256-verified downloads, including models packaged in archives.
- Hardware tiers calibrated from measured speed.
- Optional, experimental overlapped-speech pass (install `voxlock-int8`).

### Known limitations

- Not yet tested on physical audio hardware or on a Mac with real audio.
- Overlapped speech on real meetings and heavy background babble still lose words (AMI WER 22–35 %).
- Installers are unsigned unless the signing secrets are configured (`docs/RELEASING.md`).
