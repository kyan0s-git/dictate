# Changelog

All notable changes to Dictate. Generated from conventional commits by scripts/bump-version.mjs.

## 0.2.0

### Features

- **Weak audio.**
  - Quiet recordings (a far-away teacher, a low input gain) are levelled before transcription and speaker detection: up to +30 dB, with peaks limited. The saved audio is unchanged.
  - Live captions follow the room's noise floor instead of a fixed threshold, so a quiet speaker is captioned too.
  - A lecture recorded 22 dB too quietly went from 18.6 % to 8.0 % WER.
- **Teacher vs classmates.**
  - With the Lecture template, the teacher and the classmates near the computer are told apart and named "Teacher" / "Classmate N" (renaming still works).
  - A far-away teacher split into two speakers is merged back.
  - Classmates' remarks are dimmed in the transcript and kept out of the lecture notes unless they are questions.
- **Pause and resume.** The recorder has explicit Pause and Resume buttons next to Start and Stop, plus one in the sidebar while recording. The paused state is shown at once, and the meters and clock dim.
- The eval has classroom cases (far teacher, near classmates, weak variants) with teacher and role metrics.

### Fixes

- Deleting a session also deletes its per-session settings (note template choice, speaker roles).

### Known limitations

- Teacher/classmate labelling is measured on synthetic classrooms only. A classmate the speaker detection does not separate is labelled as the teacher.
- Everything in 0.1.0's list still applies.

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
